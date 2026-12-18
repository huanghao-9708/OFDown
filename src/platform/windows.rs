use super::*;
use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt};
use windows_sys::Win32::{
    Foundation::{GENERIC_READ, GENERIC_WRITE},
    Storage::FileSystem::{
        DELETE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_RENAME_INFO, FileRenameInfo,
        SetFileInformationByHandle,
    },
};

pub(crate) fn open_part(j: &Job, new: bool) -> Result<fs::File> {
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .access_mode(GENERIC_READ | GENERIC_WRITE | DELETE)
        .share_mode(0)
        .create_new(new)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(j.part())
        .map_err(io)
}

pub(crate) fn file_id(file: &fs::File) -> Result<String> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::*;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle stays open, and info points to a writable struct.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io(std::io::Error::last_os_error()));
    }
    if info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        return Err("临时文件类型改变，已停止操作".into());
    }
    if info.nNumberOfLinks != 1 {
        return Err("临时文件存在其他硬链接，已停止操作".into());
    }
    Ok(format!(
        "{}:{}:{}",
        info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow
    ))
}

pub fn clean(j: &Job) -> Result<()> {
    if j.completed_at.is_none()
        && !matches!(j.phase, Phase::Done | Phase::Seeding)
        && j.part().try_exists().map_err(io)?
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            DELETE, FILE_DISPOSITION_INFO, FileDispositionInfo, SetFileInformationByHandle,
        };
        let f = fs::OpenOptions::new()
            .access_mode(DELETE)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(j.part())
            .map_err(io)?;
        if Some(file_id(&f)?) != j.file_id {
            return Err("临时文件已被替换，未删除任何内容".into());
        }
        let info = FILE_DISPOSITION_INFO { DeleteFile: true };
        // SAFETY: delete through the same checked handle, even if a pathname changes.
        if unsafe {
            SetFileInformationByHandle(
                f.as_raw_handle(),
                FileDispositionInfo,
                std::ptr::from_ref(&info).cast(),
                std::mem::size_of_val(&info) as u32,
            )
        } == 0
        {
            return Err(io(std::io::Error::last_os_error()));
        }
    }
    Ok(())
}

pub(crate) fn rename_checked(file: &fs::File, _src: &Path, dest: &Path) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    let path = dest.as_os_str().encode_wide().collect::<Vec<_>>();
    let bytes = std::mem::size_of_val(path.as_slice());
    let size = size_of::<FILE_RENAME_INFO>() + bytes;
    // Allocate zero-filled, pointer-aligned backing for the variable-length
    // UTF-16 path. The zeroed union sets ReplaceIfExists to FALSE.
    let mut data = vec![0usize; size.div_ceil(size_of::<usize>())];
    let info = data.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    // SAFETY: the buffer has space for the header, every path unit and a NUL.
    // It stays alive during the synchronous call, as does the exclusive file.
    let ok = unsafe {
        (*info).FileNameLength = bytes as u32;
        std::ptr::copy_nonoverlapping(
            path.as_ptr(),
            std::ptr::addr_of_mut!((*info).FileName).cast::<u16>(),
            path.len(),
        );
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileRenameInfo,
            info.cast(),
            size as u32,
        )
    };
    if ok == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub(crate) fn mark_internet(path: &Path) -> Result<()> {
    let mut stream = path.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    fs::write(stream, b"[ZoneTransfer]\r\nZoneId=3\r\n").map_err(io)
}

use std::ptr::{null, null_mut};
use windows_sys::Win32::{Foundation::LocalFree, Security::Cryptography::*};

pub(crate) fn crypt(_root: &Path, data: &[u8], protect: bool) -> Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr().cast_mut(),
    };
    let mut out = CRYPT_INTEGER_BLOB::default();
    // SAFETY: DPAPI reads input during this call and allocates out with LocalAlloc.
    unsafe {
        let ok = if protect {
            CryptProtectData(
                &input,
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        } else {
            CryptUnprotectData(
                &input,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        if ok == 0 || out.pbData.is_null() {
            return Err("当前 Windows 用户无法保护或读取下载地址".into());
        }
        let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(out.pbData.cast());
        Ok(bytes)
    }
}

#[cfg(any(feature = "bt", test))]
pub(crate) fn rename_exclusive(src: &Path, dest: &Path) -> std::io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};
    let from = src.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let to = dest
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect::<Vec<_>>();
    // SAFETY: live, NUL-terminated source and destination. No replacement flag.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

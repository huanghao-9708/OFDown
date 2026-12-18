use super::{Result, io};
use std::{os::windows::ffi::OsStrExt, path::Path, ptr::null_mut};
use windows_sys::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetVolumeInformationW, GetVolumePathNameW,
};

fn wide(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain([0]).collect()
}

pub fn available(path: &Path) -> Result<u64> {
    let path = wide(path);
    let mut free = 0;
    // SAFETY: path is NUL-terminated and free is writable until return.
    if unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut free, null_mut(), null_mut()) } == 0 {
        return Err(io(std::io::Error::last_os_error()));
    }
    Ok(free)
}

// Publishing requires Windows alternate data streams and stable local identity.
pub(crate) fn check(path: &Path) -> Result<()> {
    let raw = wide(path);
    let mut root = vec![0u16; raw.len().max(260) + 1];
    let mut name = [0u16; 32];
    // SAFETY: all paths and buffers live through the synchronous Win32 calls.
    let ok = unsafe {
        GetVolumePathNameW(raw.as_ptr(), root.as_mut_ptr(), root.len() as u32) != 0
            && matches!(GetDriveTypeW(root.as_ptr()), 2 | 3)
            && GetVolumeInformationW(
                root.as_ptr(),
                null_mut(),
                0,
                null_mut(),
                null_mut(),
                null_mut(),
                name.as_mut_ptr(),
                name.len() as u32,
            ) != 0
    };
    if !ok || !name.starts_with(&[78, 84, 70, 83, 0]) {
        return Err("请选择本机 NTFS 文件夹，以便安全续传和保存来源标记".into());
    }
    Ok(())
}

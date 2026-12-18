//! Current-user registration is changed only by explicit actions in System integration.
use super::*;
use std::{io, ptr};
use windows_sys::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS},
    System::Registry::*,
    UI::{
        Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify, ShellExecuteW},
        WindowsAndMessaging::SW_SHOWNORMAL,
    },
};

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const APPS: &str = r"Software\RegisteredApplications";
const CAPABILITIES: &str = r"Software\OFDown\Capabilities";
const TORRENT: &str = r"Software\Classes\OFDown.Torrent";
const MAGNET: &str = r"Software\Classes\OFDown.Magnet";
const APP: &str = "OFDown";

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

fn missing(status: u32) -> bool {
    matches!(status, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND)
}

fn checked(status: u32) -> ofdown::Result<()> {
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(format!(
            "Windows 注册表操作失败 · {}",
            io::Error::from_raw_os_error(status as i32)
        ))
    }
}

fn get(key: &str, name: &str) -> ofdown::Result<Option<String>> {
    let key = wide(key);
    let name = wide(name);
    let mut buffer = [0u16; 4096];
    let mut len = size_of_val(&buffer) as u32;
    // The buffers are terminated UTF-16 and len is the buffer's byte capacity.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut len,
        )
    };
    if missing(status) {
        return Ok(None);
    }
    checked(status)?;
    let text = buffer.split(|n| *n == 0).next().unwrap_or_default();
    String::from_utf16(text)
        .map(Some)
        .map_err(|_| "注册值包含无效字符".into())
}

fn write(key: &str, name: &str, value: Option<&str>) -> ofdown::Result<()> {
    let key = wide(key);
    let name = wide(name);
    let Some(value) = value else {
        // Only this named value is removed. Other applications' values are untouched.
        let status = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) };
        return if missing(status) {
            Ok(())
        } else {
            checked(status)
        };
    };
    let data = wide(value);
    let mut handle = ptr::null_mut();
    // Keep handle ownership within the write and close it on either result.
    checked(unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            0,
            ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            ptr::null(),
            &mut handle,
            ptr::null_mut(),
        )
    })?;
    let status = unsafe {
        let code = RegSetValueExW(
            handle,
            name.as_ptr(),
            0,
            REG_SZ,
            data.as_ptr().cast(),
            (data.len() * size_of::<u16>()) as u32,
        );
        RegCloseKey(handle);
        code
    };
    checked(status)
}

fn command(args: &str) -> ofdown::Result<String> {
    let exe = std::env::current_exe().map_err(|_| "无法确定 OFDown 程序位置")?;
    let path = exe.to_str().ok_or("程序路径含无效字符")?;
    if path.contains('"') {
        return Err("程序路径不可用于系统注册".into());
    }
    Ok(format!("\"{path}\" {args}"))
}

fn login_status() -> ofdown::Result<Option<bool>> {
    let expected = command("--login")?;
    Ok(get(RUN, APP)?.map(|actual| actual == expected))
}

fn change_login(enabled: bool) -> ofdown::Result<()> {
    let expected = command("--login")?;
    if expected.encode_utf16().count() >= 260 {
        return Err("程序路径过长，请将程序放在路径较短的固定目录".into());
    }
    if let Some(actual) = get(RUN, APP)?
        && actual != expected
    {
        return Err("已有其他位置的 OFDown 登录启动，请先在原版本中撤销".into());
    }
    write(RUN, APP, enabled.then_some(&expected))
}

type Entry = (String, &'static str, String);

fn associations() -> ofdown::Result<Vec<Entry>> {
    let expected = command("--open \"%1\"")?;
    Ok(vec![
        (TORRENT.into(), "", "OFDown BT 种子".into()),
        (
            format!(r"{TORRENT}\shell\open\command"),
            "",
            expected.clone(),
        ),
        (MAGNET.into(), "", "OFDown 磁力链接".into()),
        (MAGNET.into(), "URL Protocol", String::new()),
        (format!(r"{MAGNET}\shell\open\command"), "", expected),
        (CAPABILITIES.into(), "ApplicationName", APP.into()),
        (
            CAPABILITIES.into(),
            "ApplicationDescription",
            "使用 OFDown 核对并添加 BT 种子和磁力链接".into(),
        ),
        (
            format!(r"{CAPABILITIES}\FileAssociations"),
            ".torrent",
            "OFDown.Torrent".into(),
        ),
        (
            format!(r"{CAPABILITIES}\URLAssociations"),
            "magnet",
            "OFDown.Magnet".into(),
        ),
        (APPS.into(), APP, CAPABILITIES.into()),
    ])
}

fn change_associations(enable: bool) -> ofdown::Result<()> {
    let mut plan = associations()?;
    if !enable {
        plan.reverse();
    }
    let prior = plan
        .iter()
        .map(|(key, name, _)| get(key, name))
        .collect::<ofdown::Result<Vec<_>>>()?;
    if plan
        .iter()
        .zip(&prior)
        .any(|((_, _, expected), old)| old.as_ref().is_some_and(|text| text != expected))
    {
        return Err("已有不同的 OFDown 关联注册，请先在原版本中撤销".into());
    }
    for (index, (key, name, value)) in plan.iter().enumerate() {
        if let Err(error) = write(key, name, enable.then_some(value)) {
            for ((key, name, _), original) in plan[..index].iter().zip(&prior).rev() {
                let _ = write(key, name, original.as_deref());
            }
            return Err(error);
        }
    }
    // Inform the shell after editing the public capabilities. Windows chooses defaults.
    unsafe {
        SHChangeNotify(
            SHCNE_ASSOCCHANGED as i32,
            SHCNF_IDLIST,
            ptr::null(),
            ptr::null(),
        )
    };
    Ok(())
}

fn default_apps() -> ofdown::Result<()> {
    let uri = wide("ms-settings:defaultapps");
    // The constant URI is passed directly to the shell with no command-line input.
    let result = unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            ptr::null(),
            uri.as_ptr(),
            ptr::null(),
            ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if result as isize <= 32 {
        Err("无法打开 Windows 默认应用设置".into())
    } else {
        Ok(())
    }
}

pub(super) fn action(ui: &App, command: &str) {
    let status = (|| -> ofdown::Result<&str> {
        let description = match command {
            "login-enable" => {
                change_login(true)?;
                "将于当前用户登录时启动"
            }
            "login-disable" => {
                change_login(false)?;
                "登录启动已撤销"
            }
            "associate-enable" => {
                change_associations(true)?;
                "已注册，请在 Windows 中选择默认应用"
            }
            "associate-disable" => {
                change_associations(false)?;
                "OFDown 的关联注册已移除"
            }
            "default-apps" => {
                default_apps()?;
                "已打开 Windows 默认应用设置"
            }
            _ => "",
        };
        ui.set_login_status(
            match login_status()? {
                Some(true) => "已注册当前版本",
                Some(false) => "指向其他程序位置",
                None => "未注册",
            }
            .into(),
        );
        let registered = get(APPS, APP)?.is_some();
        ui.set_association_status(
            if registered {
                "已注册候选应用"
            } else {
                "未注册"
            }
            .into(),
        );
        Ok(description)
    })();
    ui.set_warning(status.map(str::to_owned).unwrap_or_else(|e| e).into());
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn registry_values_round_trip_in_an_isolated_key() {
        let key = format!(r"Software\OFDownTest-{}", uuid::Uuid::new_v4());
        struct Cleanup(String);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let key = wide(&self.0);
                // The key contains this test's UUID and has no application settings.
                unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, key.as_ptr()) };
            }
        }
        let _cleanup = Cleanup(key.clone());
        assert_eq!(get(&key, "值").unwrap(), None);
        write(
            &key,
            "值",
            Some("\"C:\\测试 路径\\OFDown.exe\" --open \"%1\""),
        )
        .unwrap();
        assert_eq!(
            get(&key, "值").unwrap().as_deref(),
            Some("\"C:\\测试 路径\\OFDown.exe\" --open \"%1\"")
        );
        write(&key, "值", None).unwrap();
        assert_eq!(get(&key, "值").unwrap(), None);
        let plan = associations().unwrap();
        assert!(
            plan.iter()
                .any(|(key, name, _)| key.ends_with("URLAssociations") && *name == "magnet")
        );
        assert!(plan.iter().all(|(key, _, _)| !key.contains("UserChoice")));
    }
}

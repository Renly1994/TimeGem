use crate::{app::Settings, decode, encode, hotkey::Hotkey};
#[cfg(not(test))]
use windows_sys::Win32::System::Registry::*;
use std::{io, mem::size_of, path::{Path, PathBuf}, ptr::null_mut};
use windows_sys::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::RemoteDesktop::*,
        UI::WindowsAndMessaging::*,
    },
};

const STARTUP: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const ENTRY: PCWSTR = w!("时间宝石 · 常驻回录");
// 调试构建使用独立的设置，不影响正在使用的正式版。
const OPTIONS: PCWSTR =
    if cfg!(debug_assertions) { w!("Software\\TimeGemRust.Dev") } else { w!("Software\\TimeGemRust") };
const PROFILE: PCWSTR = w!("Resident");
const FOLDER: PCWSTR = w!("Folder");
const HOTKEY: PCWSTR = w!("Hotkey");
const DIRECT_SAVE: PCWSTR = w!("DirectSave");
const SOUND: PCWSTR = w!("Sound");
const UPDATE: PCWSTR = w!("Update");
const STAGED: PCWSTR = w!("Staged");
const BACKUP: PCWSTR = w!("Backup");
const CHECKED: PCWSTR = w!("Checked");
const SEEN: PCWSTR = w!("Seen");
const VISIBLE: PCWSTR = w!("Visible");
const REWIND: PCWSTR = w!("Rewind");
// 设置格式的版本。旧版本的记录不再读取，重新走一次首次设置。
const VERSION: u32 = 2;

// 开机项只指向用户确认过的这份程序，手动运行其他副本不会继承录屏权限。
fn command() -> io::Result<String> {
    let path = std::env::current_exe()?;
    let cmd = format!("\"{}\" --resident", path.display());
    if cmd.encode_utf16().count() >= 260 {
        return Err(io::Error::other("程序路径过长，请移到更短的目录。"));
    }
    Ok(cmd)
}

// 仅在测试中使用线程独立的内存设置，避免读写真实用户注册表。
#[cfg(test)]
thread_local! {
    static VALUES: std::cell::RefCell<std::collections::HashMap<String, String>> = std::cell::RefCell::default();
}
#[cfg(test)]
fn read(_: PCWSTR, name: PCWSTR) -> Option<String> {
    let name = unsafe { windows::core::PCWSTR(name).to_string().unwrap() };
    VALUES.with_borrow(|values| values.get(&name).cloned())
}
#[cfg(test)]
fn write(_: PCWSTR, name: PCWSTR, text: &str) -> io::Result<()> {
    let name = unsafe { windows::core::PCWSTR(name).to_string().unwrap() };
    VALUES.with_borrow_mut(|values| values.insert(name, text.into()));
    Ok(())
}

#[cfg(not(test))]
fn read(key: PCWSTR, name: PCWSTR) -> Option<String> {
    let mut buffer = [0u16; 1024];
    let mut bytes = size_of_val(&buffer) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            name,
            RRF_RT_REG_SZ,
            null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if status != ERROR_SUCCESS || bytes < 2 {
        return None;
    }
    String::from_utf16(&buffer[..(bytes as usize / 2) - 1]).ok()
}

#[cfg(not(test))]
fn write(key: PCWSTR, name: PCWSTR, text: &str) -> io::Result<()> {
    let value = crate::win::wide(text);
    let status = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            key,
            name,
            REG_SZ,
            value.as_ptr().cast(),
            size_of_val(value.as_slice()) as u32,
        )
    };
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(status as i32))
    }
}

pub fn display(monitor: HMONITOR) -> Option<String> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    if monitor.is_null() || unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo) } == 0 {
        return None;
    }
    let n = info.szDevice.iter().position(|&u| u == 0)?;
    String::from_utf16(&info.szDevice[..n]).ok().filter(|s| !s.is_empty())
}

pub fn save(s: Settings) -> io::Result<()> {
    let screen = display(s.monitor as _).ok_or_else(|| io::Error::other("当前显示器已断开。"))?;
    // 显示器句柄只在当前会话有效，磁盘上只记设备名和位置。
    let value = format!("{screen}|{}", encode(VERSION, Settings { monitor: 1, ..s }));
    if read(OPTIONS, PROFILE).as_deref() != Some(&value) {
        write(OPTIONS, PROFILE, &value)?;
    }
    Ok(())
}

// 原目录失效时，设置页仍显示原路径，等用户确认后再恢复录制。
pub fn selected_folder() -> Option<PathBuf> {
    let path = PathBuf::from(read(OPTIONS, FOLDER)?);
    path.is_absolute().then_some(path)
}
pub fn folder() -> Option<PathBuf> {
    selected_folder().filter(|path| path.is_dir())
}
pub fn check_folder(path: &Path) -> io::Result<&str> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
    if !path.is_absolute() {
        return Err(io::Error::other("请选择录像保存位置。"));
    }
    let text = path.to_str().filter(|s| s.encode_utf16().count() < 1000)
        .ok_or_else(|| io::Error::other("文件夹路径过长。"))?;
    std::fs::create_dir_all(path)?;
    // 目录已存在也未必能写入，试建临时文件，句柄关闭时由系统删除。
    let probe = path.join(format!(".timegem-{}.tmp", std::process::id()));
    std::fs::OpenOptions::new().write(true).create_new(true).custom_flags(FILE_FLAG_DELETE_ON_CLOSE).open(probe)?;
    Ok(text)
}

// 选定的目录也是首次确认的标记。最后才写入，失败时恢复原来的开机项。
pub fn confirm_folder(text: &str, login: bool) -> io::Result<()> {
    if login == enabled() {
        return write(OPTIONS, FOLDER, text);
    }
    let previous = read(STARTUP, ENTRY);
    let set = |cmd: Option<&str>| cmd.map_or_else(delete_startup, |s| write(STARTUP, ENTRY, s));
    set(login.then(command).transpose()?.as_deref())?;
    write(OPTIONS, FOLDER, text).inspect_err(|_| {
        let _ = set(previous.as_deref());
    })
}

// 桌面是否正显示在远程桌面或远程控制软件的虚拟显示器上。
fn remote() -> bool {
    unsafe {
        if GetSystemMetrics(SM_REMOTESESSION) != 0 {
            return true;
        }
        for i in 0.. {
            let mut d = DISPLAY_DEVICEW { cb: size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
            if EnumDisplayDevicesW(null_mut(), i, &mut d, 0) == 0 {
                break;
            }
            if d.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP != 0 && virtual_adapter(&d.DeviceID) {
                return true;
            }
        }
        false
    }
}
// 虚拟显示驱动挂在 ROOT 下，真实显卡挂在 PCI 等总线上。
fn virtual_adapter(id: &[u16]) -> bool {
    String::from_utf16_lossy(&id[..id.len().min(5)]).eq_ignore_ascii_case("ROOT\\")
}
// 录制中的宝石和回看画面能否被远程与截屏看到。用户没有指定时，按当前是否远程决定。
pub fn visible() -> bool {
    read(OPTIONS, VISIBLE).map_or_else(remote, |v| v == "1")
}
// 回看和直存共用同一个快捷键。
pub fn hotkey() -> Hotkey {
    read(OPTIONS, HOTKEY).and_then(|s| Hotkey::decode(&s)).unwrap_or_default()
}
pub fn set_hotkey(key: Hotkey) -> io::Result<()> {
    write(OPTIONS, HOTKEY, &key.encode())
}
pub fn direct_save() -> bool {
    read(OPTIONS, DIRECT_SAVE).as_deref() == Some("1")
}
pub fn set_direct_save(on: bool) -> io::Result<()> {
    write(OPTIONS, DIRECT_SAVE, if on { "1" } else { "0" })
}
// 是否录制电脑播放的声音，默认录制。
pub fn sound() -> bool {
    read(OPTIONS, SOUND).as_deref() != Some("0")
}
pub fn set_sound(on: bool) -> io::Result<()> {
    write(OPTIONS, SOUND, if on { "1" } else { "0" })
}
// 打开回看时的倒流动画：0 完整，1 快速，2 直接播放。
pub fn rewind() -> u8 {
    read(OPTIONS, REWIND).and_then(|s| s.parse().ok()).filter(|n| *n <= 2).unwrap_or(0)
}
pub fn set_rewind(mode: u8) -> io::Result<()> {
    write(OPTIONS, REWIND, &mode.to_string())
}
// 是否自动检查并下载新版本，默认开启。
pub fn update() -> bool {
    read(OPTIONS, UPDATE).as_deref() != Some("0")
}
pub fn set_update(on: bool) -> io::Result<()> {
    write(OPTIONS, UPDATE, if on { "1" } else { "0" })
}
// 已下载、等待换上的版本。
pub fn staged() -> Option<String> {
    read(OPTIONS, STAGED).filter(|s| !s.is_empty())
}
pub fn set_staged(text: &str) -> io::Result<()> {
    write(OPTIONS, STAGED, text)
}
// 只清理与更新前记录一致的旧程序。
pub fn backup() -> Option<String> {
    read(OPTIONS, BACKUP).filter(|s| !s.is_empty())
}
pub fn set_backup(hash: &str) -> io::Result<()> {
    write(OPTIONS, BACKUP, hash)
}
// 上次成功检查更新的时间。
pub fn checked() -> u64 {
    read(OPTIONS, CHECKED).and_then(|s| s.parse().ok()).unwrap_or(0)
}
pub fn set_checked(time: u64) {
    let _ = write(OPTIONS, CHECKED, &time.to_string());
}
// 记下运行过的版本。与上次不同，说明刚刚换过版本。
pub fn upgraded(version: &str) -> bool {
    let last = read(OPTIONS, SEEN);
    if last.as_deref() != Some(version) {
        let _ = write(OPTIONS, SEEN, version);
    }
    last.is_some_and(|v| v != version)
}
pub fn set_visible(on: bool) -> io::Result<()> {
    write(OPTIONS, VISIBLE, if on { "1" } else { "0" })
}

#[cfg(test)]
fn delete_startup() -> io::Result<()> {
    write(STARTUP, ENTRY, "")
}

#[cfg(not(test))]
fn delete_startup() -> io::Result<()> {
    let status = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, STARTUP, ENTRY) };
    if matches!(status, ERROR_SUCCESS | ERROR_FILE_NOT_FOUND) {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(status as i32))
    }
}

pub fn enabled() -> bool {
    command().is_ok_and(|cmd| read(STARTUP, ENTRY).as_deref() == Some(&cmd))
}

pub fn load() -> Option<Settings> {
    let raw = read(OPTIONS, PROFILE)?;
    let (screen, fields) = raw.split_once('|')?;
    let (version, mut s) = decode(fields)?;
    if version != VERSION {
        return None;
    }
    let target = unsafe { MonitorFromPoint(s.point?, MONITOR_DEFAULTTONULL) };
    if display(target).as_deref() == Some(screen) {
        s.monitor = target as isize;
    } else {
        // 显示器换了：其余选项照旧，位置回到主屏右侧。
        place(&mut s);
    }
    Some(s)
}
// 默认停靠在主屏右侧中部。
pub fn place(s: &mut Settings) {
    unsafe {
        let target = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as _, ..Default::default() };
        GetMonitorInfoW(target, &mut mi);
        let r = mi.rcMonitor;
        s.monitor = target as isize;
        s.point = Some(POINT { x: r.right - 1, y: r.top + (r.bottom - r.top) * 2 / 5 });
    }
}

pub fn unlocked() -> bool {
    unsafe {
        let mut buf = null_mut();
        let mut len = 0;
        if WTSQuerySessionInformationW(null_mut(), WTS_CURRENT_SESSION, WTSSessionInfoEx, &mut buf, &mut len) == 0
            || buf.is_null()
        {
            return false;
        }
        let available = if len as usize >= size_of::<WTSINFOEXW>() {
            let info = &*buf.cast::<WTSINFOEXW>();
            let state = &info.Data.WTSInfoExLevel1;
            info.Level == 1
                && state.SessionState == WTSActive
                && state.SessionFlags == WTS_SESSIONSTATE_UNLOCK as i32
        } else {
            false
        };
        WTSFreeMemory(buf.cast());
        available
    }
}

// 锁屏和休眠可能交错到达，任一条件未解除都不能重新开始采集。
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Gate {
    locked: bool,
    sleeping: bool,
    disconnected: bool,
    ending: bool,
}
impl Gate {
    pub fn blocked(self) -> bool {
        self.locked || self.sleeping || self.disconnected || self.ending
    }
    pub fn event(&mut self, msg: u32, code: u32) -> bool {
        let previous = *self;
        match (msg, code) {
            (WM_WTSSESSION_CHANGE, WTS_SESSION_LOCK | WTS_SESSION_LOGOFF) => self.locked = true,
            (WM_WTSSESSION_CHANGE, WTS_SESSION_UNLOCK | WTS_SESSION_LOGON) => self.locked = false,
            (WM_WTSSESSION_CHANGE, WTS_CONSOLE_DISCONNECT | WTS_REMOTE_DISCONNECT) => self.disconnected = true,
            (WM_WTSSESSION_CHANGE, WTS_CONSOLE_CONNECT | WTS_REMOTE_CONNECT) => self.disconnected = false,
            (WM_POWERBROADCAST, PBT_APMSUSPEND) => self.sleeping = true,
            (WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND | PBT_APMRESUMECRITICAL) => {
                self.sleeping = false
            }
            (WM_QUERYENDSESSION, _) => self.ending = true,
            (WM_ENDSESSION, 0) => self.ending = false,
            _ => return false,
        }
        *self != previous
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn direct_save_is_opt_in() {
        assert!(!direct_save());
        set_direct_save(true).unwrap();
        assert!(direct_save());
        set_direct_save(false).unwrap();
        assert!(!direct_save());
    }
    #[test]
    fn setup_invalid_save_location_never_falls_back() {
        let exe = std::env::current_exe().unwrap();
        write(OPTIONS, FOLDER, exe.to_str().unwrap()).unwrap();
        assert_eq!(selected_folder().as_ref(), Some(&exe));
        assert!(crate::win::folder().is_err());
        assert!(check_folder(&exe).is_err());
        assert!(check_folder(Path::new("")).is_err());
    }
    #[test]
    fn setup_confirmed_folder_and_login() {
        let dir = std::env::temp_dir().join(format!("timegem-options-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let text = check_folder(&dir).unwrap();
        assert!(!dir.join(format!(".timegem-{}.tmp", std::process::id())).exists());
        assert!(folder().is_none());
        confirm_folder(text, true).unwrap();
        assert_eq!(folder(), Some(dir.clone()));
        assert!(enabled());
        confirm_folder(text, false).unwrap();
        assert!(!enabled());
        std::fs::remove_dir(dir).unwrap();
        assert!(folder().is_none());
    }
    #[test]
    fn remote_display_drivers_are_recognised() {
        let id = |s: &str| s.encode_utf16().collect::<Vec<_>>();
        assert!(virtual_adapter(&id("Root\\GameViewerIddDriver")));
        assert!(!virtual_adapter(&id("PCI\\VEN_8086&DEV_46A3")));
        assert!(!virtual_adapter(&[]));
    }
    #[test]
    fn login_command_has_quoted_location() {
        let value = command().unwrap();
        assert!(value.starts_with('"') && value.ends_with("\" --resident"));
    }
    #[test]
    fn repeated_resume_keeps_recent_frames() {
        let mut g = Gate::default();
        assert!(g.event(WM_POWERBROADCAST, PBT_APMSUSPEND));
        assert!(g.event(WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC));
        assert!(!g.event(WM_POWERBROADCAST, PBT_APMRESUMESUSPEND));
        assert!(!g.event(WM_WTSSESSION_CHANGE, WTS_SESSION_UNLOCK));
    }
    #[test]
    fn wake_does_not_unlock() {
        let mut g = Gate::default();
        g.event(WM_WTSSESSION_CHANGE, WTS_SESSION_LOCK);
        g.event(WM_POWERBROADCAST, PBT_APMSUSPEND);
        g.event(WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC);
        g.event(WM_DISPLAYCHANGE, 0);
        assert!(g.blocked());
        g.event(WM_WTSSESSION_CHANGE, WTS_SESSION_UNLOCK);
        assert!(!g.blocked());
    }
    #[test]
    fn disconnect_blocks_after_unlock() {
        let mut g = Gate::default();
        g.event(WM_WTSSESSION_CHANGE, WTS_CONSOLE_DISCONNECT);
        g.event(WM_WTSSESSION_CHANGE, WTS_SESSION_UNLOCK);
        assert!(g.blocked());
        g.event(WM_WTSSESSION_CHANGE, WTS_CONSOLE_CONNECT);
        assert!(!g.blocked());
        g.event(WM_QUERYENDSESSION, 0);
        assert!(g.blocked());
        g.event(WM_ENDSESSION, 0);
        assert!(!g.blocked());
    }
}

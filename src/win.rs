use std::{
    ffi::OsString,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::PathBuf,
    ptr::{null, null_mut},
};
use windows_sys::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::{Com::CoTaskMemFree, LibraryLoader::GetModuleHandleW, SystemInformation::GetLocalTime},
        UI::{Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
    },
};

pub const PENDANT: PCWSTR = w!("TimeGemRust.Pendant.96D6");
pub const REVIEW: PCWSTR = w!("TimeGemRust.Review.96D6");
pub const OPEN: u32 = WM_APP + 11;
pub const PICKED: u32 = WM_APP + 13;
pub const UPDATED: u32 = WM_APP + 14;
pub const OVERLAY: u32 = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED;
pub type Ui<T> = Result<T, String>;

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
pub fn message(s: &str) {
    unsafe {
        MessageBoxW(null_mut(), wide(s).as_ptr(), w!("时间宝石"), MB_ICONINFORMATION | MB_OK | MB_TOPMOST);
    }
}
pub unsafe fn cursor() -> POINT {
    let mut p = POINT::default();
    GetCursorPos(&mut p);
    p
}
pub unsafe fn track(hwnd: HWND) {
    let mut tr = TRACKMOUSEEVENT {
        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as _,
        dwFlags: TME_LEAVE,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    TrackMouseEvent(&mut tr);
}
pub unsafe fn icon() -> HICON {
    LoadIconW(GetModuleHandleW(null()), 1 as PCWSTR)
}
pub unsafe fn register(proc: WNDPROC) -> Ui<()> {
    let mut wc = WNDCLASSW {
        hInstance: GetModuleHandleW(null()),
        lpfnWndProc: proc,
        hIcon: icon(),
        lpszClassName: PENDANT,
        hCursor: LoadCursorW(null_mut(), IDC_ARROW),
        ..Default::default()
    };
    if RegisterClassW(&wc) == 0 {
        return Err("无法注册吊坠窗口。".into());
    }
    wc.lpszClassName = REVIEW;
    wc.hbrBackground = GetStockObject(BLACK_BRUSH);
    if RegisterClassW(&wc) == 0 {
        return Err("无法注册回看窗口。".into());
    }
    Ok(())
}
pub struct Window(pub HWND);
impl Window {
    pub unsafe fn new(class: PCWSTR, ex: u32, style: u32, parent: HWND, bounds: RECT) -> Ui<Self> {
        let h = CreateWindowExW(
            ex,
            class,
            w!("时间宝石"),
            style,
            bounds.left,
            bounds.top,
            (bounds.right - bounds.left).max(1),
            (bounds.bottom - bounds.top).max(1),
            parent,
            null_mut(),
            GetModuleHandleW(null()),
            null(),
        );
        if h.is_null() {
            return Err("无法创建时间宝石窗口。".into());
        }
        Ok(Self(h))
    }
    // 不让窗口进入录像。代价是远程控制软件同样看不到它，所以只用于录制中的宝石和回看画面。
    pub unsafe fn shield(&self, on: bool) {
        SetWindowDisplayAffinity(self.0, if on { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE });
    }
    pub unsafe fn show(&self) {
        ShowWindow(self.0, SW_SHOWNOACTIVATE);
    }
    pub unsafe fn hide(&self) {
        ShowWindow(self.0, SW_HIDE);
    }
}
impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.0);
        }
    }
}

pub fn videos() -> std::io::Result<PathBuf> {
    unsafe {
        let mut path = null_mut();
        if SHGetKnownFolderPath(&FOLDERID_Videos, 0, null_mut(), &mut path) < 0 || path.is_null() {
            return Err(std::io::Error::other("无法定位视频文件夹"));
        }
        let mut len = 0;
        while *path.add(len) != 0 {
            len += 1;
        }
        let dir = PathBuf::from(OsString::from_wide(std::slice::from_raw_parts(path, len)));
        CoTaskMemFree(path.cast());
        Ok(dir.join("时间宝石"))
    }
}
pub fn folder() -> std::io::Result<PathBuf> {
    crate::resident::folder().ok_or_else(|| std::io::Error::other("保存位置不可用，请在设置中重新选择。"))
}
pub unsafe fn open_folder() {
    match folder() {
        Ok(path) => {
            let dir: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
            ShellExecuteW(null_mut(), w!("open"), dir.as_ptr(), null(), null(), SW_SHOWNORMAL);
        }
        Err(e) => message(&e.to_string()),
    }
}
pub unsafe fn open_link(url: &str) {
    ShellExecuteW(null_mut(), w!("open"), wide(url).as_ptr(), null(), null(), SW_SHOWNORMAL);
}
// 文件夹对话框要求单线程套间，放在独立线程里运行，选好后通知窗口。
pub fn pick_folder(owner: HWND, start: PathBuf, result: std::sync::Arc<std::sync::Mutex<Option<PathBuf>>>) {
    use windows::{
        core::HSTRING,
        Win32::{Foundation::HWND as Hwnd, System::Com::*, UI::Shell::*},
    };
    let owner = owner as isize;
    std::thread::spawn(move || unsafe {
        if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() {
            let picked = (|| -> windows::core::Result<PathBuf> {
                let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
                d.SetOptions(FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST)?;
                d.SetTitle(&HSTRING::from("选择录像保存位置"))?;
                let start = start.ancestors().find(|p| p.is_dir()).unwrap_or(&start);
                if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(start), None) {
                    let _ = d.SetFolder(&item);
                }
                d.Show(Some(Hwnd(owner as _)))?;
                let name = d.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
                let path = PathBuf::from(name.to_string().unwrap_or_default());
                CoTaskMemFree(Some(name.0 as _));
                Ok(path)
            })();
            if let Ok(path) = picked {
                *result.lock().unwrap() = Some(path);
            }
            CoUninitialize();
        }
        PostMessageW(owner as HWND, PICKED, 0, 0);
    });
}
pub type SaveTask = std::thread::JoinHandle<std::io::Result<bool>>;

// 按下保存时确定目录和文件名，磁盘访问和声音编码交给后台线程。
pub fn save_clip(clip: crate::video::Clip) -> Option<SaveTask> {
    let mut t = SYSTEMTIME::default();
    unsafe {
        GetLocalTime(&mut t);
    }
    let folder = crate::resident::selected_folder()?;
    let name = format!(
        "回看 {:04}-{:02}-{:02} {:02}-{:02}-{:02}-{:03}.mp4",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    );
    std::thread::Builder::new()
        .name("timegem-save".into())
        .spawn(move || crate::mp4::save(&folder.join(name), &clip))
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{resident, video::{Buffer, Profile, SECOND}};

    #[test]
    fn background_save_uses_selected_folder_and_reports_write_errors() {
        let dir = std::env::temp_dir().join(format!("timegem-save-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        resident::confirm_folder(dir.to_str().unwrap(), false).unwrap();
        let mut buffer = Buffer::new(Profile::default(), 64, 64);
        let key = [0, 0, 1, 0x67, 66, 0, 30, 1, 0, 0, 1, 0x68, 6, 1, 0, 0, 1, 0x65, 9];
        buffer.push(0, true, key.into());
        let clip = buffer.snapshot(75 * SECOND).tail(60);
        assert!(save_clip(clip.clone()).unwrap().join().unwrap().unwrap());
        let file = std::fs::read_dir(&dir).unwrap().next().unwrap().unwrap().path();
        assert_eq!(file.extension().unwrap(), "mp4");
        assert_eq!(&std::fs::read(&file).unwrap()[4..8], b"ftyp");
        std::fs::remove_file(file).unwrap();
        std::fs::remove_dir(dir).unwrap();
        assert!(save_clip(clip).unwrap().join().unwrap().is_err());
    }
}

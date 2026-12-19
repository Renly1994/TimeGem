#![windows_subsystem = "windows"]
mod app;
mod art;
mod audio;
mod capture;
mod codec;
mod gpu;
mod hotkey;
mod mp4;
mod paint;
mod panel;
mod play;
mod resident;
mod review;
mod stage;
mod update;
mod video;
mod win;

use app::{Action, App, Settings};
use std::{
    cell::{Cell, RefCell},
    io::{Read, Write},
    os::windows::{ffi::OsStrExt, process::CommandExt},
    process::{Command, Stdio},
    ptr::{null, null_mut},
};
use win::{message, Ui};
use windows_sys::{
    core::w,
    Win32::{Foundation::*, System::Threading::*, UI::WindowsAndMessaging::*},
};

// 窗口在同一线程上。Win32 同步回调有可能重入，只允许最外层分派修改界面。
thread_local! {
    static UI:RefCell<Option<App>>=const{RefCell::new(None)};
    static GATE:Cell<resident::Gate> = Cell::new(resident::Gate::default());
    static INTERRUPT:Cell<Option<Action>>=const{Cell::new(None)};
    static NOTICE:RefCell<Option<String>>=const{RefCell::new(None)};
}
unsafe extern "system" fn dispatch(w: HWND, msg: u32, wp: usize, lp: isize) -> isize {
    let mut gate = GATE.get();
    let ending = msg == WM_ENDSESSION && wp != 0;
    if ending || gate.event(msg, wp as u32) {
        GATE.set(gate);
        let action = if ending { Action::Quit } else { Action::Stop };
        if INTERRUPT.get() != Some(Action::Quit) {
            INTERRUPT.set(Some(action));
        }
        PostThreadMessageW(GetCurrentThreadId(), WM_NULL, 0, 0);
        if msg != WM_DISPLAYCHANGE {
            return 1;
        }
    }
    let result = UI.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else { return None };
        let app = guard.as_mut()?;
        let answer = match app.handle(w, msg, wp, lp) {
            Ok(value) => value,
            Err(e) => {
                NOTICE.replace(Some(e));
                Some(0)
            }
        };
        if app.action != Action::Running {
            PostThreadMessageW(GetCurrentThreadId(), WM_NULL, 0, 0);
        }
        answer
    });
    result.unwrap_or_else(|| DefWindowProcW(w, msg, wp, lp))
}
unsafe fn run(settings: Settings, owner: HANDLE) -> Ui<(Action, Settings)> {
    let _engine = paint::Engine::new().ok_or("无法初始化窗口绘制。")?;
    INTERRUPT.set(None);
    GATE.set(resident::Gate::default());
    UI.replace(Some(App::new(settings, owner)?));
    let mut msg = MSG::default();
    let action = loop {
        let ok = GetMessageW(&mut msg, null_mut(), 0, 0);
        if ok <= 0 {
            break Action::Quit;
        }
        TranslateMessage(&msg);
        DispatchMessageW(&msg);
        let action = UI.with_borrow(|a| a.as_ref().unwrap().action);
        if matches!(action, Action::Quit | Action::Restart) {
            break action;
        }
        match INTERRUPT.take() {
            Some(Action::Quit) => break Action::Quit,
            Some(Action::Stop) if !owner.is_null() && action == Action::Running => {
                UI.with_borrow_mut(|a| a.as_mut().unwrap().pause());
            }
            Some(Action::Stop) if action == Action::Arm => {
                UI.with_borrow_mut(|a| a.as_mut().unwrap().action = Action::Running);
                continue;
            }
            _ => {}
        }
        if action != Action::Running {
            break action;
        }
        if let Some(e) = NOTICE.take() {
            message(&e);
        }
    };
    let settings = UI.take().unwrap().settings();
    if let Some(e) = NOTICE.take() {
        message(&e);
    }
    Ok((action, settings))
}

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

// 只有父进程写入的显示器、位置和选项经过管道。所有画面都留在回录进程中。
fn encode(id: u32, s: Settings) -> String {
    let pt = s.point.unwrap_or_default();
    format!(
        "{} {} {} {} {} {} {}",
        id,
        s.monitor,
        pt.x,
        pt.y,
        s.profile.seconds,
        s.profile.eco as u8,
        s.dock
    )
}
fn decode(line: &str) -> Option<(u32, Settings)> {
    let mut it = line.split_whitespace();
    let id = it.next()?.parse().ok()?;
    let monitor = it.next()?.parse().ok()?;
    let point = Some(POINT { x: it.next()?.parse().ok()?, y: it.next()?.parse().ok()? });
    let seconds = it.next()?.parse().ok()?;
    let flag = |value: &str| match value {
        "0" => Some(false),
        "1" => Some(true),
        _ => None,
    };
    let eco = flag(it.next()?)?;
    let dock = it.next()?.parse().ok()?;
    if monitor == 0 || !matches!(seconds, 60 | 300 | 600) || dock > 2 || it.next().is_some() {
        return None;
    }
    Some((id, Settings { point, monitor, profile: video::Profile { eco, seconds }, dock }))
}

// 录制进程结束的原因：0 为停止录制，回到待机。
const QUIT: u32 = 1;
const RESTART: u32 = 2;

unsafe fn session() -> Option<()> {
    let mut input = String::new();
    std::io::stdin().take(256).read_to_string(&mut input).ok()?;
    let (pid, settings) = decode(&input)?;
    if pid == 0 || pid == std::process::id() {
        return None;
    }
    let h = OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
    if h.is_null() {
        return None;
    }
    let parent = Handle(h);
    let mut buf = vec![0u16; 32768];
    let mut n = buf.len() as u32;
    if QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut n) == 0 {
        return None;
    }
    if !std::env::current_exe().ok()?.as_os_str().encode_wide().eq(buf[..n as usize].iter().copied()) {
        return None;
    }
    let _com = codec::Apartment::init().ok()?;
    let (action, settings) = match run(settings, parent.0) {
        Ok(s) => s,
        Err(e) => {
            message(&e);
            (Action::Stop, settings)
        }
    };
    let code = match action {
        Action::Quit => QUIT,
        Action::Restart => RESTART,
        _ => 0,
    };
    let line = encode(code, settings);
    writeln!(std::io::stdout(), "{line}").ok()
}
fn record(settings: Settings) -> std::io::Result<(u32, Settings)> {
    let mut child = Command::new(std::env::current_exe()?)
        .arg("--session")
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let sent = writeln!(child.stdin.take().unwrap(), "{}", encode(std::process::id(), settings));
    let result = child.wait_with_output()?;
    sent?;
    if result.status.success() {
        if let Ok(line) = std::str::from_utf8(&result.stdout) {
            if let Some(result) = decode(line) {
                return Ok(result);
            }
        }
    }
    Err(std::io::Error::other("回录进程已结束，缓存已释放。"))
}
// 调试构建可以和正在使用的正式版同时运行。
const MUTEX: windows_sys::core::PCWSTR = if cfg!(debug_assertions) {
    w!("Local\\TimeGemRust.Dev.96D6")
} else {
    w!("Local\\TimeGemRust.Pendant.96D6")
};
unsafe fn acquire_instance(name: windows_sys::core::PCWSTR) -> Ui<Option<Handle>> {
    let h = CreateMutexW(null(), 0, name);
    if h.is_null() {
        return Err("无法创建时间宝石进程。".into());
    }
    Ok((GetLastError() != ERROR_ALREADY_EXISTS).then_some(Handle(h)))
}
unsafe fn launch() -> Ui<()> {
    let arg = std::env::args_os().nth(1);
    let login = arg.as_deref() == Some(std::ffi::OsStr::new("--resident"));
    if arg.as_deref() == Some(std::ffi::OsStr::new("--session")) {
        win::register(Some(dispatch))?;
        if session().is_none() {
            std::process::exit(1)
        }
        return Ok(());
    }
    let Some(mutex) = acquire_instance(MUTEX)? else {
        let other = FindWindowW(win::PENDANT, null());
        if !login && !other.is_null() {
            PostMessageW(other, win::OPEN, 0, 0);
        }
        return Ok(());
    };
    let enabled = resident::enabled();
    if login && !enabled {
        return Ok(());
    }
    // 上次已经下载好新版本：先换上再打开。
    let mutex = if update::ready().is_some() {
        drop(mutex);
        if update::apply(if login { &["--resident"] } else { &[] }) {
            return Ok(());
        }
        let Some(instance) = acquire_instance(MUTEX)? else { return Ok(()) };
        instance
    } else {
        mutex
    };
    win::register(Some(dispatch))?;
    let mut settings = resident::load().unwrap_or_default();
    if settings.point.is_none() {
        resident::place(&mut settings);
    }
    // 打开即录。只有还没选过保存位置时，才先停下来询问。
    let mut auto = resident::folder().is_some();
    let restart = loop {
        let chosen = if auto {
            auto = false;
            settings
        } else {
            let (action, chosen) = run(settings, null_mut())?;
            if action != Action::Arm {
                break action == Action::Restart;
            }
            chosen
        };
        match record(chosen) {
            Ok((0, s)) => settings = s,
            Ok((code, _)) => break code == RESTART,
            Err(e) => {
                settings = chosen;
                message(&format!("回录未完成。{e}"));
            }
        }
    };
    drop(mutex);
    if restart && !update::apply(&[]) {
        // 没能换上新版本，仍然打开原来的版本。
        Command::new(std::env::current_exe().map_err(|e| e.to_string())?).spawn().map_err(|e| e.to_string())?;
    }
    Ok(())
}
fn main() {
    if let Err(e) = unsafe { launch() } {
        message(&e);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn update_retry_respects_another_running_instance() {
        let name = win::wide(&format!("Local\\TimeGem.Test.{}", std::process::id()));
        unsafe {
            let first = acquire_instance(name.as_ptr()).unwrap().unwrap();
            assert!(acquire_instance(name.as_ptr()).unwrap().is_none());
            drop(first);
            assert!(acquire_instance(name.as_ptr()).unwrap().is_some());
        }
    }
    #[test]
    fn windows_metadata_matches_package_version() {
        let version = env!("CARGO_PKG_VERSION");
        assert!(include_str!("../app.manifest").contains(&format!("version=\"{version}.0\"")));
        let rc = include_str!("../resources.rc");
        for field in ["FileVersion", "ProductVersion"] {
            assert!(rc.contains(&format!("VALUE \"{field}\", \"{version}\"")));
            assert!(rc.contains(&format!("{} {},0", field.to_uppercase(), version.replace('.', ","))));
        }
    }
    #[test]
    fn session_roundtrip() {
        let s = Settings {
            point: Some(POINT { x: -2180, y: 91 }),
            monitor: 65539,
            profile: video::Profile { seconds: 600, eco: true },
            dock: 2,
        };
        let (id, read) = decode(&encode(306, s)).unwrap();
        assert_eq!(id, 306);
        assert_eq!(read.point.unwrap().x, -2180);
        assert_eq!(read.profile.seconds, 600);
        assert!(read.profile.eco && read.dock == 2);
    }
    #[test]
    fn rejects_incomplete_or_invalid_session() {
        for v in ["", "1 0 120 400 60 0 0", "1 42 1024 90 200 0 1", "0 33 100 47 60 2 0", "1 11 0 0 300 0 3", "1 11 0 0 300 0", "1 11 0 0 300 0 1 1"] {
            assert!(decode(v).is_none());
        }
    }
}

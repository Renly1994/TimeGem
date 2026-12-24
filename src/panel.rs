use crate::{
    app::Settings,
    art::{self, Entry, Form, Kit, Look, EDGE},
    hotkey::{self, Hotkey},
    paint::{Canvas, Code, WallImage},
    resident, update,
    video::{now, SECOND},
    win::*,
};
use std::{
    mem::size_of,
    path::PathBuf,
    ptr::null_mut,
    sync::{Arc, Mutex},
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    UI::{
        Controls::WM_MOUSELEAVE,
        HiDpi::*,
        Input::{Ime::ImmAssociateContext, KeyboardAndMouse::*},
        WindowsAndMessaging::*,
    },
};

pub const REPLAY: usize = 1;
pub const TOGGLE: usize = 2;
pub const FOLDER: usize = 3;
pub const SETUP: usize = 4;
pub const EXIT: usize = 5;
pub const UPDATE: usize = 6;

pub fn entries(recording: bool, ready: bool, shortcut: &str) -> Vec<Entry> {
    let item = |id, text: &str, hint: &str, enabled| Entry { id, text: text.into(), hint: hint.into(), enabled };
    vec![
        item(REPLAY, "回看最近 10 秒", shortcut, ready),
        item(TOGGLE, if recording { "停止录制" } else { "开始录制" }, "", true),
        item(0, "", "", false),
        item(FOLDER, "打开保存文件夹", "", true),
        item(SETUP, "设置", "", true),
        renewal(),
        item(0, "", "", false),
        item(EXIT, "退出", "", true),
    ]
}

// 更新一项的文字随进度变化。
fn renewal() -> Entry {
    let current = format!("v{}", update::VERSION);
    let (text, hint, enabled) = match (update::busy(), update::ready()) {
        (Some(0), _) => ("正在检查更新".into(), String::new(), false),
        (Some(n), _) => ("正在下载新版本".into(), format!("{n}%"), false),
        (None, Some(v)) => (format!("重启更新到 v{v}"), String::new(), true),
        _ => ("检查更新".into(), current, true),
    };
    Entry { id: UPDATE, text, hint, enabled }
}

const SUPPORTERS: &str = "https://renly1994.github.io/xiaotang-daozai/supporters/v1/wall.webp";
const SHOP: &str = "https://www.16688.com.cn/shop/S431810";

// 目标点所在显示器的工作区与缩放。
unsafe fn screen(p: POINT) -> (RECT, f32) {
    let monitor = MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST);
    let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as _, ..Default::default() };
    GetMonitorInfoW(monitor, &mut mi);
    let (mut dx, mut dy) = (96, 96);
    GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
    (mi.rcWork, dx as f32 / 96.)
}
unsafe fn open(at: POINT) -> Ui<Window> {
    let ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED;
    let r = RECT { left: at.x, top: at.y, right: at.x + 1, bottom: at.y + 1 };
    Window::new(REVIEW, ex, WS_POPUP, null_mut(), r)
}
unsafe fn present(w: &Window) {
    ShowWindow(w.0, SW_SHOW);
    SetForegroundWindow(w.0);
    SetFocus(w.0);
    SetTimer(w.0, 1, 33, None);
}
fn unpack(lp: isize, scale: f32) -> (f32, f32) {
    ((lp as i16) as f32 / scale, ((lp >> 16) as i16) as f32 / scale)
}

pub struct Menu {
    pub window: Window,
    canvas: Canvas,
    entries: Vec<Entry>,
    pub status: String,
    pub stats: String,
    lit: bool,
    scale: f32,
    at: POINT,
    hot: usize,
    born: i64,
}
impl Menu {
    pub unsafe fn new(kit: &mut Kit, entries: Vec<Entry>, status: String, lit: bool) -> Ui<Self> {
        let p = cursor();
        let (work, scale) = screen(p);
        let e = (EDGE * scale) as i32;
        let (w, h) = ((art::MENU_W * scale) as i32, (art::menu_height(&entries) * scale) as i32);
        // 靠近屏幕底部（例如托盘）时向上展开。
        let top = if p.y + h > work.bottom { p.y - h } else { p.y };
        let at = POINT {
            x: p.x.min(work.right - w).max(work.left) - e,
            y: top.min(work.bottom - h).max(work.top) - e,
        };
        let window = open(at)?;
        let mut m = Self { window, canvas: Canvas::default(), entries, status, stats: String::new(), lit, scale, at, hot: 0, born: now() };
        m.draw(kit);
        present(&m.window);
        Ok(m)
    }
    fn draw(&mut self, kit: &mut Kit) {
        let t = (now() - self.born) as f32 / SECOND as f32;
        let look = Look { title: "时间宝石", status: &self.status, stats: &self.stats, lit: self.lit, spin: t };
        art::menu(&mut self.canvas, kit, self.scale, &self.entries, self.hot, &look);
        let k = art::ease(t / 0.13);
        let y = self.at.y + ((1. - k) * 6. * self.scale) as i32;
        self.canvas.show(self.window.0, self.at.x, y, (k * 255.) as u8);
    }
    // 返回 Some(编号) 表示菜单结束，0 为未选择。
    pub unsafe fn handle(&mut self, kit: &mut Kit, msg: u32, wp: usize, lp: isize) -> Option<usize> {
        let (x, y) = unpack(lp, self.scale);
        match msg {
            WM_TIMER => {
                // 点到菜单之外即关闭。菜单可能拿不到前台，所以不能只依赖失焦消息。
                let down = |k: u16| GetAsyncKeyState(k as _) as u16 & 0x8000 != 0;
                let p = cursor();
                let e = (EDGE * self.scale) as i32;
                let inside = (self.at.x + e..self.at.x + self.canvas.w - e).contains(&p.x)
                    && (self.at.y + e..self.at.y + self.canvas.h - e).contains(&p.y);
                let pressed = down(VK_LBUTTON) || down(VK_RBUTTON);
                if pressed && !inside && now() - self.born > SECOND / 5 {
                    return Some(0);
                }
                self.draw(kit);
            }
            WM_MOUSEMOVE => {
                track(self.window.0);
                self.hot = art::menu_hit(&self.entries, x, y);
            }
            WM_MOUSELEAVE => self.hot = 0,
            WM_LBUTTONUP => {
                let id = art::menu_hit(&self.entries, x, y);
                return (id != 0).then_some(id);
            }
            WM_ACTIVATE if (wp & 0xffff) as u32 == WA_INACTIVE => return Some(0),
            WM_KEYDOWN => {
                let ids: Vec<_> = self.entries.iter().filter(|e| e.enabled && e.id != 0).map(|e| e.id).collect();
                let i = ids.iter().position(|&i| i == self.hot);
                match wp as u16 {
                    VK_ESCAPE => return Some(0),
                    VK_RETURN if self.hot != 0 => return Some(self.hot),
                    VK_DOWN => self.hot = ids[i.map_or(0, |i| (i + 1) % ids.len())],
                    VK_UP => self.hot = ids[i.map_or(ids.len() - 1, |i| (i + ids.len() - 1) % ids.len())],
                    _ => {}
                }
            }
            _ => {}
        }
        None
    }
}

pub enum Outcome {
    Stay,
    Cancel,
    Done(Settings),
}
struct Wall {
    pending: std::sync::mpsc::Receiver<(Option<WallImage>, &'static str)>,
    image: Option<WallImage>,
    status: &'static str,
    scroll: f32,
    last: Option<(i32, f32)>,
}
impl Wall {
    fn open() -> Self {
        let (tx, pending) = std::sync::mpsc::channel();
        // 解码与下载都放在后台，离开页面即释放窗口持有的像素。
        let _ = std::thread::Builder::new().spawn(move || {
            let local = include_bytes!("../assets/supporters.webp");
            if tx.send((WallImage::decode(local), "正在更新")).is_err() { return; }
            let result = match update::get(SUPPORTERS, 2 << 20, |_| {}) {
                Ok(bytes) if bytes == local => (None, ""),
                Ok(bytes) => match WallImage::decode(&bytes) {
                    Some(image) => (Some(image), ""),
                    None => (None, "内置名单"),
                },
                Err(_) => (None, "内置名单"),
            };
            let _ = tx.send(result);
        });
        Self { pending, image: None, status: "加载中", scroll: 0., last: None }
    }
    fn scroll_by(&mut self, delta: f32) {
        if let Some(image) = &self.image {
            let end = (image.height(art::WALL_W) - art::WALL_H).max(0.);
            self.scroll = (self.scroll + delta).clamp(0., end);
        }
    }
    fn draw(&mut self, canvas: &mut Canvas, scale: f32, hot: i32) -> bool {
        while let Ok((image, status)) = self.pending.try_recv() {
            if image.is_some() { self.image = image; }
            self.status = status;
            self.scroll_by(0.);
            self.last = None;
        }
        if self.last == Some((hot, self.scroll)) { return false; }
        self.last = Some((hot, self.scroll));
        art::wall(canvas, scale, hot, self.image.as_ref(), self.scroll, self.status);
        true
    }
}

pub struct Setup {
    pub window: Window,
    canvas: Canvas,
    settings: Settings,
    folder: PathBuf,
    login: bool,
    visible: bool,
    sound: bool,
    update: bool,
    direct_save: bool,
    rewind: u8,
    key: Hotkey,
    // 正在等待用户按下新的快捷键。
    pub listening: bool,
    // 正在显示关于页，以及其中的收款码。
    about: bool,
    wall: Option<Wall>,
    pay: [Code; 2],
    first: bool,
    notice: String,
    picked: Arc<Mutex<Option<PathBuf>>>,
    picking: bool,
    scale: f32,
    at: POINT,
    drag: Option<POINT>,
    hot: i32,
    born: i64,
}
impl Setup {
    pub unsafe fn new(kit: &mut Kit, settings: Settings, first: bool) -> Ui<Self> {
        let (work, dpi) = screen(settings.point.unwrap_or_else(|| cursor()));
        let scale = dpi.min((work.bottom - work.top) as f32 / (art::FORM_H + 2. * EDGE));
        let size = |v: f32| ((v + 2. * EDGE) * scale) as i32;
        let at = POINT {
            x: (work.left + work.right - size(art::FORM_W)) / 2,
            y: (work.top + work.bottom - size(art::FORM_H)) / 2,
        };
        let mut s = Self {
            window: open(at)?,
            canvas: Canvas::default(),
            settings,
            folder: resident::selected_folder().map_or_else(videos, Ok).map_err(|e| e.to_string())?,
            login: resident::enabled(),
            visible: resident::visible(),
            sound: resident::sound(),
            update: resident::update(),
            direct_save: resident::direct_save(),
            rewind: resident::rewind(),
            key: resident::hotkey(),
            listening: false,
            about: false,
            wall: None,
            pay: Default::default(),
            first,
            notice: String::new(),
            picked: Arc::default(),
            picking: false,
            scale,
            at,
            drag: None,
            hot: 0,
            born: now(),
        };
        s.draw(kit);
        // 关掉输入法，否则中文状态下收不到真实的字母键。
        ImmAssociateContext(s.window.0, null_mut());
        present(&s.window);
        Ok(s)
    }
    pub fn is_first(&self) -> bool {
        self.first
    }
    pub unsafe fn focus(&self) {
        SetForegroundWindow(self.window.0);
    }
    fn draw(&mut self, kit: &mut Kit) {
        let t = (now() - self.born) as f32 / SECOND as f32;
        let alpha = (art::ease(t / 0.2) * 255.) as u8;
        if let Some(wall) = &mut self.wall {
            if wall.draw(&mut self.canvas, self.scale, self.hot) || self.drag.is_some() {
                self.canvas.show(self.window.0, self.at.x, self.at.y, 255);
            }
            return;
        }
        if self.about {
            art::about(&mut self.canvas, kit, &mut self.pay, self.scale, self.hot, t);
            self.canvas.show(self.window.0, self.at.x, self.at.y, alpha);
            return;
        }
        let folder = self.folder.display().to_string();
        let key = if self.listening { hotkey::prompt() } else { self.key.name() };
        let f = Form {
            folder: &folder,
            profile: self.settings.profile,
            dock: self.settings.dock,
            login: self.login,
            visible: self.visible,
            sound: self.sound,
            update: self.update,
            direct_save: self.direct_save,
            rewind: self.rewind,
            key: &key,
            listening: self.listening,
            first: self.first,
            notice: &self.notice,
            hot: self.hot,
        };
        art::form(&mut self.canvas, kit, self.scale, &f, t);
        self.canvas.show(self.window.0, self.at.x, self.at.y, alpha);
    }
    fn hit(&self, x: f32, y: f32) -> i32 {
        if self.wall.is_some() { return art::wall_hit(x, y); }
        if self.about { art::about_hit(x, y) } else { art::form_hit(x, y) }
    }
    // 在设置与关于之间切换；离开关于页就释放收款码图片。未点“完成”的改动保留。
    fn flip(&mut self) {
        if self.wall.take().is_none() { self.about = !self.about; }
        self.pay = Default::default();
        self.hot = 0;
    }
    fn finish(&mut self) -> Outcome {
        let before = resident::update();
        let saved = resident::check_folder(&self.folder).and_then(|folder| {
            resident::save(self.settings)?;
            // 没有改动就不写入，继续按是否远程自动决定。
            if self.visible != resident::visible() {
                resident::set_visible(self.visible)?;
            }
            resident::set_sound(self.sound)?;
            resident::set_hotkey(self.key)?;
            resident::set_direct_save(self.direct_save)?;
            resident::set_rewind(self.rewind)?;
            resident::set_update(self.update)?;
            resident::confirm_folder(folder, self.login)
        });
        match saved {
            Ok(()) => {
                // 关掉自动更新，就不再换上已经下载的版本。
                if before && !self.update {
                    update::discard();
                }
                Outcome::Done(self.settings)
            }
            Err(e) => {
                self.notice = format!("设置未生效：{e}");
                Outcome::Stay
            }
        }
    }
    pub unsafe fn handle(&mut self, kit: &mut Kit, msg: u32, wp: usize, lp: isize) -> Outcome {
        let (x, y) = unpack(lp, self.scale);
        match msg {
            WM_TIMER => self.draw(kit),
            WM_MOUSEWHEEL => {
                if let Some(wall) = &mut self.wall {
                    wall.scroll_by(-((wp >> 16) as i16 as f32) * 0.6);
                }
            }
            PICKED => {
                self.picking = false;
                if let Some(path) = self.picked.lock().unwrap().take() {
                    self.folder = path;
                    self.notice.clear();
                }
                self.focus();
            }
            // 文件夹对话框打开期间不响应其他操作。
            _ if self.picking => {}
            WM_MOUSEMOVE => {
                if let Some(o) = self.drag {
                    let p = cursor();
                    self.at = POINT { x: p.x - o.x, y: p.y - o.y };
                    self.draw(kit);
                } else {
                    track(self.window.0);
                    self.hot = self.hit(x, y);
                }
            }
            WM_MOUSELEAVE => self.hot = 0,
            WM_LBUTTONDOWN if self.hit(x, y) == 0 => {
                let p = cursor();
                self.drag = Some(POINT { x: p.x - self.at.x, y: p.y - self.at.y });
                SetCapture(self.window.0);
            }
            WM_CAPTURECHANGED => self.drag = None,
            WM_LBUTTONUP if self.drag.is_some() => {
                self.drag = None;
                ReleaseCapture();
            }
            WM_LBUTTONUP => {
                let id = self.hit(x, y);
                self.notice.clear();
                // 点到别处就放弃指定快捷键。
                self.listening = id == art::HOTKEY && !self.listening;
                if self.listening {
                    self.focus();
                }
                return self.press(id);
            }
            WM_KEYDOWN | WM_SYSKEYDOWN if self.listening => {
                if wp as u16 == VK_ESCAPE {
                    self.listening = false;
                    self.notice.clear();
                    return Outcome::Stay;
                }
                match Hotkey::pressed(wp as u32) {
                    None => {}
                    Some(Err(why)) => self.notice = why.into(),
                    Some(Ok(key)) if !key.free(self.window.0) => {
                        self.notice = format!("{} 已被其他软件占用", key.name());
                    }
                    Some(Ok(key)) => {
                        self.key = key;
                        self.listening = false;
                        self.notice.clear();
                    }
                }
                self.draw(kit);
            }
            WM_KEYDOWN if self.about && matches!(wp as u16, VK_ESCAPE | VK_RETURN) => self.flip(),
            WM_KEYDOWN if wp as u16 == VK_ESCAPE => return Outcome::Cancel,
            WM_KEYDOWN if wp as u16 == VK_RETURN => return self.finish(),
            WM_CLOSE => return Outcome::Cancel,
            _ => {}
        }
        Outcome::Stay
    }
    unsafe fn press(&mut self, id: i32) -> Outcome {
        match id {
                art::BROWSE => {
                    self.picking = true;
                    pick_folder(self.window.0, self.folder.clone(), self.picked.clone());
                }
                art::DONE => return self.finish(),
                art::ABOUT => self.flip(),
                art::SUPPORTERS => {
                    self.wall = Some(Wall::open());
                    self.hot = 0;
                }
                art::PREVIOUS | art::NEXT => {
                    if let Some(wall) = &mut self.wall {
                        let step = art::WALL_H - 42.;
                        wall.scroll_by(if id == art::NEXT { step } else { -step });
                    }
                }
                art::SHOP => {
                    // 让出最前，免得挡住打开的网页。
                    SetWindowPos(self.window.0, HWND_NOTOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                    open_link(SHOP);
                }
                art::CLOSE => return Outcome::Cancel,
                art::VISIBLE => self.visible = !self.visible,
                art::DIRECT_SAVE => self.direct_save = !self.direct_save,
                art::SOUND => self.sound = !self.sound,
                art::LOGIN => self.login = !self.login,
                art::UPDATE => self.update = !self.update,
                id if id >= art::REWIND => self.rewind = (id - art::REWIND) as u8,
                id if id >= art::DOCK => self.settings.dock = [1, 0, 2][(id - art::DOCK) as usize],
                id if id >= art::QUALITY => self.settings.profile.quality = [1, 0, 2, 3][(id - art::QUALITY) as usize],
                id if id >= art::SECONDS => {
                    self.settings.profile.seconds = [60, 300, 600][(id - art::SECONDS) as usize]
                }
                _ => {}
        }
        Outcome::Stay
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn setup() -> Setup {
        Setup {
            window: Window(null_mut()), canvas: Canvas::default(), settings: Settings::default(),
            folder: std::env::temp_dir(), login: true, visible: false, sound: true, update: true,
            direct_save: false, rewind: 0, key: Hotkey::default(), listening: false, about: false, wall: None, pay: Default::default(), first: true,
            notice: String::new(), picked: Arc::default(), picking: false, scale: 1.,
            at: POINT::default(), drag: None, hot: 0, born: 0,
        }
    }
    #[test]
    fn wall_pages_stop_at_both_ends_and_return_to_about() {
        let mut s = setup();
        s.flip();
        let (_, pending) = std::sync::mpsc::channel();
        let pic = WallImage::decode(include_bytes!("../assets/supporters.webp")).unwrap();
        let end = pic.height(art::WALL_W) - art::WALL_H;
        assert!(end > 0.);
        s.wall = Some(Wall { pending, image: Some(pic), status: "", scroll: 0., last: None });
        for _ in 0..6 { unsafe { s.press(art::NEXT); } }
        assert_eq!(s.wall.as_ref().unwrap().scroll, end);
        for _ in 0..6 { unsafe { s.press(art::PREVIOUS); } }
        assert_eq!(s.wall.as_ref().unwrap().scroll, 0.);
        unsafe { s.press(art::ABOUT); }
        assert!(s.wall.is_none() && s.about);
        assert!(WallImage::decode(b"bad").is_none());
        assert!(WallImage::decode(include_bytes!("../assets/pay_wechat.webp")).is_none());
    }
    #[test]
    #[ignore = "联网核对公开感谢墙"]
    fn live_supporters() {
        let bytes = update::get(SUPPORTERS, 2 << 20, |_| {}).unwrap();
        assert!(WallImage::decode(&bytes).is_some());
    }
    #[test]
    fn failed_setup_does_not_arm_or_register_startup() {
        let mut s = setup();
        unsafe { s.press(art::DIRECT_SAVE) };
        assert!(s.direct_save);
        // 显示器句柄无效，模拟设置保存中途失败。
        assert!(matches!(s.finish(), Outcome::Stay));
        assert!(!resident::direct_save());
        assert_eq!((resident::folder(), resident::enabled()), (None, false));
    }
}

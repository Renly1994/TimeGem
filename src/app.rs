use crate::{
    art::{self, ease, Dial, Kit, DURATIONS, SNAP},
    capture::{Load, Recorder},
    paint::Canvas,
    panel::{self, Menu, Outcome, Setup},
    resident,
    review::Review,
    skin::Skin,
    update,
    video::{now, Clip, Profile, SECOND},
    win::*,
};
use std::{mem::size_of, ptr::null_mut};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::{RemoteDesktop::*, SystemServices::MK_LBUTTON, Threading::WaitForSingleObject},
        UI::{Controls::WM_MOUSELEAVE, HiDpi::*, Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
    },
};

const TRAY: u32 = WM_APP + 12;
const KEY: i32 = 81;
const SUMMON: i32 = 82;
const FADE: f32 = 2_200_000.;
// 鼠标离开多久后缩回；传送门吸入与吐出宝石的时长。
const LINGER: i64 = 12_000_000;
const SWALLOW: f32 = 11_500_000.;
const RETURN: f32 = 6_000_000.;

pub const DOCKING: u8 = 1;
pub const HIDDEN: u8 = 2;

#[derive(Clone, Copy)]
pub struct Settings {
    pub point: Option<POINT>,
    pub monitor: isize,
    pub profile: Profile,
    // 悬浮宝石：0 常驻显示，1 拖到屏幕边缘时自动缩进去，2 平时不显示。
    pub dock: u8,
}
impl Default for Settings {
    fn default() -> Self {
        Self { point: None, monitor: 0, profile: Profile::default(), dock: DOCKING }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Running,
    Arm,
    Stop,
    Quit,
    // 退出并换上已下载的新版本。
    Restart,
}
pub struct App {
    pub action: Action,
    pub charm: Window,
    // 录制进程的父进程句柄；为空表示当前只是待机，没有录制。
    owner: HANDLE,
    taskbar: u32,
    shortcut: bool,
    summon_key: bool,
    dock: u8,
    // 贴靠方向，(0, 0) 为没有贴边。
    side: (i32, i32),
    visible: bool,
    fade: f32,
    ticked: i64,
    note_until: i64,
    last_inside: i64,
    monitor: HMONITOR,
    bounds: RECT,
    position: POINT,
    // 隐藏模式下从托盘或快捷键召唤时的临时位置。
    anchor: Option<POINT>,
    scale: f32,
    dial: Dial,
    canvas: Canvas,
    kit: Kit,
    // 录制时宝石由显卡绘制在单独的窗口上，charm 只负责接收鼠标。显卡不可用时退回 GDI+。
    skin: Option<Skin>,
    plain: bool,
    // 当前接收鼠标的范围：展开、贴边方向与是否缩进。
    glass: Option<(bool, (i32, i32), bool)>,
    // 全屏程序正在前台，宝石停止转动。
    still: bool,
    down: POINT,
    offset: POINT,
    tracking: bool,
    pressed: i32,
    dragged: bool,
    open: bool,
    opened_at: i64,
    animation: i64,
    from: f32,
    armed_at: i64,
    retry_after: i64,
    retries: u32,
    subscribed: bool,
    greeted: bool,
    // 下次考虑自动检查更新的时间；本版本是否已确认能正常录制。
    check_at: i64,
    proven: bool,
    screen_name: String,
    frozen: Clip,
    menu: Option<Menu>,
    setup: Option<Setup>,
    review: Option<Review>,
    saving: Option<(SaveTask, i64)>,
    toast: Option<Window>,
    recorder: Option<Recorder>,
    gauge: Gauge,
}
// 性能面板的读数，每秒更新一次。
#[derive(Default)]
struct Gauge {
    at: i64,
    frames: u64,
    cpu: i64,
    text: String,
}
impl Gauge {
    fn update(&mut self, t: i64, load: Load) {
        let (cpu, memory) = footprint();
        let span = t - self.at;
        if self.at != 0 && span > 0 {
            let fps = (load.frames.saturating_sub(self.frames)) as f64 * SECOND as f64 / span as f64;
            let share = (cpu - self.cpu).max(0) as f64 * 100. / span as f64 / cores() as f64;
            let speed = if fps < 0.5 { "画面静止".into() } else { format!("{fps:.0} 帧/秒") };
            self.text = format!("{speed} · 跳 {} 帧 · CPU {share:.1}% · {} MB", load.lost, memory >> 20);
        }
        (self.at, self.frames, self.cpu) = (t, load.frames, cpu);
    }
}
impl App {
    pub unsafe fn new(settings: Settings, owner: HANDLE) -> Ui<Self> {
        let charm = Window::new(PENDANT, OVERLAY, WS_POPUP, null_mut(), RECT::default())?;
        let mut a = Self {
            action: Action::Running,
            charm,
            owner,
            taskbar: RegisterWindowMessageW(w!("TaskbarCreated")),
            shortcut: false,
            summon_key: false,
            dock: settings.dock,
            side: (0, 0),
            visible: false,
            fade: 0.,
            ticked: 0,
            note_until: 0,
            last_inside: now(),
            monitor: null_mut(),
            bounds: RECT::default(),
            position: POINT::default(),
            anchor: None,
            scale: 1.,
            dial: Dial { profile: settings.profile, ..Default::default() },
            canvas: Canvas::default(),
            kit: Kit::default(),
            skin: None,
            plain: false,
            glass: None,
            still: false,
            down: POINT::default(),
            offset: POINT::default(),
            tracking: false,
            pressed: 0,
            dragged: false,
            open: false,
            opened_at: 0,
            animation: 0,
            from: 0.,
            armed_at: 0,
            retry_after: 0,
            retries: 0,
            subscribed: false,
            greeted: false,
            check_at: now() + 20 * SECOND,
            proven: false,
            screen_name: String::new(),
            frozen: Clip::default(),
            menu: None,
            setup: None,
            review: None,
            saving: None,
            toast: None,
            recorder: None,
            gauge: Gauge::default(),
        };
        a.layout(settings.point)?;
        if !owner.is_null() {
            if a.monitor as isize != settings.monitor || WaitForSingleObject(owner, 0) != WAIT_TIMEOUT {
                return Err("显示器已变更，请重新开始录制。".into());
            }
            a.armed_at = now();
            a.screen_name = resident::display(a.monitor).ok_or("无法识别当前显示器。")?;
            a.dial.paused = true;
            SetTimer(a.charm.0, 2, 1000, None);
            a.start_if_ready()?;
        }
        a.tray(NIM_ADD);
        if owner.is_null() && resident::folder().is_none() {
            let s = a.settings();
            a.setup = Some(Setup::new(&mut a.kit, s, true)?);
        }
        a.wake();
        Ok(a)
    }
    unsafe fn start_if_ready(&mut self) -> Ui<()> {
        if !self.subscribed {
            // 登录时桌面可能比会话服务更早就绪。先收到锁屏通知的订阅确认，再开始录制。
            self.subscribed = WTSRegisterSessionNotification(self.charm.0, NOTIFY_FOR_THIS_SESSION) != 0;
            if !self.subscribed {
                if now() - self.armed_at > 30 * SECOND {
                    return Err("无法接收锁屏通知，本次未开始录制。".into());
                }
                return Ok(());
            }
        }
        if crate::GATE.get().blocked() || !resident::unlocked() {
            return Ok(());
        }
        let target = MonitorFromPoint(self.position, MONITOR_DEFAULTTONULL);
        if resident::display(target).as_deref() != Some(&self.screen_name) {
            self.action = Action::Stop;
            return Err("显示器已变更，录制已停止。点击宝石可重新开始。".into());
        }
        self.layout(Some(self.position))?;
        self.armed_at = now();
        // 上次可能只是显卡暂时不可用，重新开始录制时再试一次。
        self.plain = false;
        self.shield(!resident::visible());
        self.recorder = Some(
            Recorder::start(self.monitor as isize, self.dial.profile).map_err(|e| format!("无法开始录制。{e}"))?,
        );
        self.recorder.as_mut().unwrap().set_sound(resident::sound());
        self.dial.paused = false;
        self.dial.loading = true;
        SetTimer(self.charm.0, 2, 150, None);
        self.wake();
        self.tray(NIM_MODIFY);
        Ok(())
    }
    // 清掉所有仍能引用旧画面的对象，包括已展开但还没选时长的快照。
    pub unsafe fn pause(&mut self) {
        self.menu = None;
        // 它引用着录制用的显卡设备，一并释放。
        self.shed();
        self.recorder = None;
        self.frozen = Clip::default();
        self.review = None;
        self.toast = None;
        self.hotkeys(false);
        self.dial.active = false;
        self.dial.loading = false;
        self.dial.paused = true;
        self.dial.available = 0;
        self.pressed = 0;
        self.dragged = false;
        if GetCapture() == self.charm.0 {
            ReleaseCapture();
        }
        self.toggle(false, true);
        self.wake();
        self.tray(NIM_MODIFY);
        self.retry_after = now() + SECOND;
        SetTimer(self.charm.0, 2, 1000, None);
    }
    fn remember(&self) -> Ui<()> {
        resident::save(self.settings()).map_err(|e| format!("无法保存设置。{e}"))
    }
    unsafe fn check_capture(&mut self, t: i64) -> Ui<()> {
        if WaitForSingleObject(self.owner, 0) != WAIT_TIMEOUT {
            self.action = Action::Quit;
            return Ok(());
        }
        if self.recorder.is_none() {
            if t >= self.retry_after {
                self.start_if_ready()?;
            }
            return Ok(());
        }
        if crate::GATE.get().blocked() || !resident::unlocked() {
            self.pause();
            return Ok(());
        }
        let rec = self.recorder.as_ref().unwrap();
        let m = rec.meter();
        let failure = rec.error().or_else(|| {
            (self.dial.loading && m.frames == 0 && t - self.armed_at > 8 * SECOND)
                .then(|| "未收到画面，请检查显卡驱动及媒体功能包。".to_owned())
        });
        if let Some(err) = failure {
            self.pause();
            if self.retries >= 3 {
                self.action = Action::Stop;
                return Err(err);
            }
            self.retry_after = t + SECOND * (1 << self.retries);
            self.retries += 1;
            return Ok(());
        }
        self.gauge.update(t, rec.load());
        if self.menu.is_some() {
            let status = self.status();
            if let Some(m) = &mut self.menu {
                (m.status, m.stats) = (status, self.gauge.text.clone());
            }
        }
        let still = covered(self.monitor);
        if still != self.still {
            self.still = still;
            self.wake();
        }
        if self.dial.loading && m.frames != 0 {
            self.dress();
            self.dial.loading = false;
            self.dial.active = true;
            self.dial.available = m.available;
            self.hotkeys(true);
            SetTimer(self.charm.0, 2, 1000, None);
            // 只在打开软件时提示一次，解锁恢复时不打扰。
            if !self.greeted {
                self.greeted = true;
                if resident::upgraded(update::VERSION) {
                    self.notify(concat!("已更新到 v", env!("CARGO_PKG_VERSION")), 4 * SECOND);
                } else {
                    self.notify("已开始录制", 3 * SECOND);
                }
            }
            self.tray(NIM_MODIFY);
        } else {
            if m.available >= 10 * SECOND {
                self.retries = 0;
                if !self.proven {
                    self.proven = true;
                    update::settle();
                }
            }
            if t >= self.check_at {
                self.check_at = t + 3600 * SECOND;
                if resident::update() && update::due() {
                    update::start(self.charm.0, false);
                }
            }
            if !self.open && self.dial.hovered {
                self.dial.available = m.available;
            }
        }
        self.wake();
        Ok(())
    }
    pub fn settings(&self) -> Settings {
        Settings {
            point: Some(self.position),
            monitor: self.monitor as isize,
            profile: self.dial.profile,
            dock: self.dock,
        }
    }
    unsafe fn hotkeys(&mut self, on: bool) {
        let h = self.charm.0;
        // 设置页打开期间让出快捷键，用户才能按下它来重新指定。
        if on && self.setup.is_none() {
            self.shortcut = self.shortcut || resident::hotkey().register(h, KEY);
            self.summon_key = self.summon_key || crate::hotkey::Hotkey::SUMMON.register(h, SUMMON);
        } else {
            if self.shortcut {
                UnregisterHotKey(h, KEY);
            }
            if self.summon_key {
                UnregisterHotKey(h, SUMMON);
            }
            self.shortcut = false;
            self.summon_key = false;
        }
    }
    // 隐藏模式下，宝石只在被召唤、提示或拖动时出现。首次设置完成前也不出现。
    fn present(&self, t: i64) -> bool {
        self.review.is_none()
            && !(self.owner.is_null() && self.setup.is_some())
            && (self.dock != HIDDEN || self.open || self.dial.open > 0. || t < self.note_until || self.pressed != 0)
    }
    unsafe fn wake(&mut self) {
        if self.animation == 0 && !self.visible {
            self.ticked = now();
        }
        SetTimer(self.charm.0, 1, 15, None);
    }
    unsafe fn notify(&mut self, text: &str, duration: i64) {
        self.dial.note = text.into();
        self.note_until = now() + duration;
        self.wake();
    }
    // 从托盘或快捷键唤出宝石并展开法阵。
    unsafe fn summon(&mut self) -> Ui<()> {
        if let Some(r) = &self.review {
            SetForegroundWindow(r.screen.0);
            return Ok(());
        }
        if let Some(s) = &self.setup {
            s.focus();
            return Ok(());
        }
        self.last_inside = now();
        if self.dock == HIDDEN && !self.visible {
            self.anchor = Some(cursor());
        }
        if self.dial.active {
            self.toggle(true, false);
        } else {
            let label = self.dial.label();
            self.notify(&label, 3 * SECOND);
        }
        self.wake();
        Ok(())
    }
    // 记录宝石的位置，并判断它是否贴着屏幕边缘。
    unsafe fn layout(&mut self, location: Option<POINT>) -> Ui<()> {
        // 录制进程始终停留在开始时的显示器上，拖动只在这块屏幕内有效。
        if self.monitor.is_null() || self.owner.is_null() {
            self.monitor = MonitorFromPoint(location.unwrap_or_else(|| cursor()), MONITOR_DEFAULTTONEAREST);
        }
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as _, ..Default::default() };
        if GetMonitorInfoW(self.monitor, &mut mi) == 0 {
            return Err("找不到当前显示器。".into());
        }
        self.bounds = mi.rcMonitor;
        let b = self.bounds;
        let (width, height) = ((b.right - b.left) as f32, (b.bottom - b.top) as f32);
        let (mut dx, mut dy) = (96, 96);
        GetDpiForMonitor(self.monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        self.scale = (dx as f32 / 96.).min(width / 410.).min(height / 475.);
        let m = (SNAP * self.scale) as i32;
        let p = location.unwrap_or(POINT { x: b.right, y: b.top + (b.bottom - b.top) * 2 / 5 });
        self.position =
            POINT { x: p.x.clamp(b.left + m, b.right - m), y: p.y.clamp(b.top + m, b.bottom - m) };
        self.side = (0, 0);
        if self.dock == DOCKING {
            let near = m + (14. * self.scale) as i32;
            let p = self.position;
            // 与相邻显示器相接的边不能藏，否则宝石会露到另一块屏幕上。
            let free = |x: i32, y: i32| MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL).is_null();
            if b.right - p.x <= near && free(b.right + 8, p.y) {
                self.side = (1, 0);
                self.position.x = b.right - m;
            } else if p.x - b.left <= near && free(b.left - 8, p.y) {
                self.side = (-1, 0);
                self.position.x = b.left + m;
            } else if p.y - b.top <= near && free(p.x, b.top - 8) {
                self.side = (0, -1);
                self.position.y = b.top + m;
            }
        }
        self.dial.edge = (self.side.0 as f32 * SNAP, self.side.1 as f32 * SNAP);
        Ok(())
    }
    // 宝石中心当前的屏幕坐标：展开时让整个法阵留在屏幕内。
    fn centre(&self) -> POINT {
        let s = self.scale;
        let rest = self.anchor.unwrap_or(self.position);
        let (x, y) = (rest.x as f32, rest.y as f32);
        let (half, top, bottom) = art::OPEN_EXTENT;
        let b = self.bounds;
        let fit = |v: i32, lo: f32, hi: f32| (v as f32).min(hi).max(lo.min(hi));
        let u = fit(rest.x, b.left as f32 + half * s, b.right as f32 - half * s);
        let v = fit(rest.y, b.top as f32 + top * s, b.bottom as f32 - bottom * s);
        let t = ease(self.dial.open);
        POINT { x: (x + (u - x) * t).round() as i32, y: (y + (v - y) * t).round() as i32 }
    }
    unsafe fn shield(&self, on: bool) {
        self.charm.shield(on);
        if let Some(s) = &self.skin {
            s.window.shield(on);
        }
    }
    unsafe fn reveal(&self, on: bool) {
        let windows = [Some(&self.charm), self.skin.as_ref().map(|s| &s.window)];
        for w in windows.into_iter().flatten() {
            if on { w.show() } else { w.hide() }
        }
    }
    // 换成显卡绘制。失败时继续使用 GDI+，不影响录制。
    unsafe fn dress(&mut self) {
        let Some(device) = self.recorder.as_ref().and_then(Recorder::device) else { return };
        if self.plain || self.skin.is_some() {
            return;
        }
        let size = |v: f32| (v * self.scale).ceil() as u32;
        match Skin::new(self.charm.0, &device, size(art::STAGE.0), size(art::STAGE.1)) {
            Ok(s) => {
                s.window.shield(!resident::visible());
                self.skin = Some(s);
                self.glass = None;
                self.show();
                if self.visible {
                    self.reveal(true);
                }
            }
            Err(_) => self.plain = true,
        }
    }
    unsafe fn shed(&mut self) {
        if self.skin.take().is_some() {
            self.show();
        }
    }
    // 法阵展开后的中心。显卡版本的窗口固定在这里，展开时只移动其中的图形，不会抖动。
    fn spread(&self) -> POINT {
        let s = self.scale;
        let rest = self.anchor.unwrap_or(self.position);
        let (half, top, bottom) = art::OPEN_EXTENT;
        let b = self.bounds;
        let fit = |v: i32, lo: f32, hi: f32| (v as f32).min(hi).max(lo.min(hi)).round() as i32;
        POINT {
            x: fit(rest.x, b.left as f32 + half * s, b.right as f32 - half * s),
            y: fit(rest.y, b.top as f32 + top * s, b.bottom as f32 - bottom * s),
        }
    }
    unsafe fn glow(&mut self, c: POINT) -> bool {
        let base = self.spread();
        let scale = self.scale;
        let size = |v: f32| (v * scale).ceil() as u32;
        let (w, h) = (size(art::STAGE.0), size(art::STAGE.1));
        let Some(skin) = &mut self.skin else { return false };
        let middle = (w as f32 * 0.5, (art::OPEN_EXTENT.1 * scale).round());
        let origin = (middle.0 + (c.x - base.x) as f32, middle.1 + (c.y - base.y) as f32);
        let (dial, kit) = (&self.dial, &mut self.kit);
        let done = skin
            .resize(w, h)
            .and_then(|_| skin.draw(origin, scale, self.fade.clamp(0., 1.), |p| art::charm_on(p, kit, dial)));
        if done.is_err() {
            self.plain = true;
            self.skin = None;
            return false;
        }
        skin.place(base.x - middle.0 as i32, base.y - middle.1 as i32);
        // 透明的鼠标感应层只在形状变化时重画，平时只跟着移动。
        let docked = self.side != (0, 0);
        let open = self.dial.open > 0.;
        let shape = (open, self.side, self.dial.tuck >= 1.);
        let half = if open { 140. } else { 56. };
        let edge = (half * scale).ceil() as i32 * 2;
        if self.glass != Some(shape) || self.canvas.w != edge {
            let dial = &self.dial;
            self.canvas.paint(edge, edge, (edge as f32 * 0.5, edge as f32 * 0.5), scale, |p| {
                if open {
                    p.dot(0., 0., 139., 0x01000000);
                } else if docked {
                    art::sense(p, dial);
                } else {
                    p.dot(0., 0., 40., 0x01000000);
                }
            });
            self.glass = Some(shape);
        }
        self.canvas.show(self.charm.0, c.x - edge / 2, c.y - edge / 2, 255);
        true
    }
    fn show(&mut self) {
        if !self.visible || self.review.is_some() {
            return;
        }
        let c = self.centre();
        let b = self.bounds;
        // 提示文字不能伸出屏幕。
        let half = art::label_width(&self.dial.label()) * 0.5 + 6.;
        let (l, r) = ((b.left - c.x) as f32 / self.scale, (b.right - c.x) as f32 / self.scale);
        self.dial.shift = if half > r { r - half } else if -half < l { l + half } else { 0. };
        if unsafe { self.glow(c) } {
            return;
        }
        self.glass = None;
        art::charm(&mut self.canvas, &mut self.kit, &self.dial, self.scale);
        let top = (art::extent(&self.dial).1 * self.scale) as i32;
        let alpha = (self.fade.clamp(0., 1.) * 255.).round() as u8;
        self.canvas.show(self.charm.0, c.x - self.canvas.w / 2, c.y - top, alpha);
    }
    unsafe fn hit(&self) -> i32 {
        if !self.visible || self.fade < 0.5 {
            return 0;
        }
        let (p, c) = (cursor(), self.centre());
        self.dial.hit((p.x - c.x) as f32 / self.scale, (p.y - c.y) as f32 / self.scale)
    }
    fn state(&self) -> &'static str {
        if self.dial.paused {
            "锁屏中，暂停录制"
        } else if self.dial.loading {
            "正在启动"
        } else if self.dial.active {
            "正在录制"
        } else {
            "未在录制"
        }
    }
    unsafe fn tray(&self, cmd: u32) {
        let mut info = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as _,
            hWnd: self.charm.0,
            uID: 1,
            uFlags: NIF_ICON | NIF_TIP | NIF_MESSAGE,
            uCallbackMessage: TRAY,
            hIcon: icon(),
            ..Default::default()
        };
        let key = if self.shortcut {
            let key = resident::hotkey().name();
            if resident::direct_save() {
                format!("\n{key} 保存最近 {} 分钟", self.dial.profile.seconds / 60)
            } else {
                format!("\n{key} 回看最近 10 秒")
            }
        } else {
            String::new()
        };
        let tip = format!("时间宝石 · {}{key}", self.state());
        for (dst, src) in info.szTip.iter_mut().zip(tip.encode_utf16()) {
            *dst = src;
        }
        Shell_NotifyIconW(cmd, &info);
    }
    unsafe fn toggle(&mut self, open: bool, instant: bool) {
        self.open = open;
        self.dial.hot = 0;
        if open {
            self.opened_at = now();
            self.last_inside = self.opened_at;
            self.dial.note.clear();
            self.note_until = 0;
            // 第一次点击确定片段终点，选时长期间后台录制继续。
            if let Some(rec) = &self.recorder {
                self.frozen = rec.snapshot(self.opened_at);
                self.dial.available = self.frozen.duration();
            }
            SetTimer(self.charm.0, 3, 300, None);
        } else {
            self.frozen = Clip::default();
            KillTimer(self.charm.0, 3);
        }
        self.from = self.dial.open;
        let to = if open { 1. } else { 0. };
        if instant || self.from == to {
            self.dial.open = to;
            self.animation = 0;
            self.show();
        } else {
            self.animation = now();
        }
        self.wake();
    }
    // 统一的动画时钟：展开收起、淡入淡出、贴边滑动与宝石自转。
    unsafe fn animate(&mut self, t: i64) {
        let dt = ((t - self.ticked).clamp(0, SECOND / 5)) as f32;
        self.ticked = t;
        if self.animation != 0 {
            let u = (t - self.animation) as f32 / if self.open { 5_200_000. } else { 2_800_000. };
            let to = if self.open { 1. } else { 0. };
            self.dial.open = self.from + (to - self.from) * u.clamp(0., 1.);
            if u >= 1. {
                self.dial.open = to;
                self.animation = 0;
            }
        }
        if !self.dial.note.is_empty() && t >= self.note_until {
            self.dial.note.clear();
        }
        if (self.dial.active || self.dial.loading) && !(self.still && !self.open) {
            self.dial.spin += dt / SECOND as f32;
        }
        if self.dial.hovered || self.open || self.pressed != 0 || !self.dial.note.is_empty() || self.dial.loading {
            self.last_inside = t;
        }
        let away = self.side != (0, 0) && t - self.last_inside > LINGER;
        let goal = if away { 1. } else { 0. };
        self.dial.time += dt / SECOND as f32;
        let tuck = self.dial.tuck;
        self.dial.tuck =
            if tuck < goal { (tuck + dt / SWALLOW).min(goal) } else { (tuck - dt / RETURN).max(goal) };
        let target = if self.present(t) { 1. } else { 0. };
        if self.fade < target {
            self.fade = (self.fade + dt / FADE).min(1.);
        } else if self.fade > target {
            self.fade = (self.fade - dt / FADE).max(0.);
        }
        if self.fade > 0. && !self.visible && self.review.is_none() {
            self.visible = true;
            self.show();
            self.reveal(true);
        }
        self.show();
        if self.fade == 0. && self.visible {
            self.visible = false;
            self.anchor = None;
            self.reveal(false);
            self.dial.hovered = false;
        }
        let settled = self.animation == 0 && self.fade == target && self.dial.tuck == goal;
        let h = self.charm.0;
        // 动画期间与法阵展开时满帧（GDI+ 版本展开后 30 帧）；平时宝石缓慢自转 12 帧；缩进屏幕边或隐藏后完全停下。
        if !settled {
            SetTimer(h, 1, 15, None);
        } else if self.dial.open > 0. {
            SetTimer(h, 1, if self.skin.is_some() { 15 } else { 33 }, None);
        } else if self.still && self.dial.note.is_empty() && !self.dial.hovered && self.dial.active && !(self.side != (0, 0) && self.dial.tuck < 1.) {
            // 全屏程序在前台时，宝石静止，不再占用任何资源。
            KillTimer(h, 1);
        } else if self.visible && self.dial.tuck < 1. && (self.dial.active || self.dial.loading || self.side != (0, 0)) {
            SetTimer(h, 1, 80, None);
        } else if self.dial.note.is_empty() {
            KillTimer(h, 1);
        }
    }
    unsafe fn save_notice(&mut self, text: &str, warning: bool) {
        SetTimer(self.charm.0, 4, if self.saving.is_some() { 100 } else { 2500 }, None);
        if self.toast.is_none() {
            let style = OVERLAY | WS_EX_TRANSPARENT;
            let Ok(w) = Window::new(REVIEW, style, WS_POPUP, null_mut(), RECT::default()) else { return };
            w.shield(!resident::visible());
            self.toast = Some(w);
        }
        if let Some(w) = &self.toast {
            let mut c = Canvas::default();
            art::save_notice(&mut c, &mut self.kit, self.scale, text, warning);
            c.show(w.0, self.bounds.right - c.w, self.bounds.top, 255);
            w.show();
        }
    }
    unsafe fn direct_save(&mut self) {
        if self.saving.is_some() {
            self.save_notice("上一段还在保存，请稍后再试", true);
            return;
        }
        let Some(rec) = &self.recorder else { return };
        // 独立取按键时的快照，不改变时间盘里已选好的片段。
        let clip = rec.snapshot(now()).tail(self.dial.profile.seconds);
        let duration = clip.duration();
        if duration < SECOND {
            self.save_notice("录制不足 1 秒，请稍后再试", true);
            return;
        }
        self.saving = save_clip(clip).map(|task| (task, duration));
        if self.saving.is_some() {
            self.save_notice("正在保存回放…", false);
        } else {
            self.save_notice("无法开始保存，请检查保存位置", true);
        }
    }
    unsafe fn poll_save(&mut self) {
        if self.saving.as_ref().is_some_and(|(task, _)| !task.is_finished()) {
            return;
        }
        KillTimer(self.charm.0, 4);
        let Some((task, duration)) = self.saving.take() else {
            self.toast = None;
            return;
        };
        let result = task.join();
        if self.dial.active {
            match result {
                Ok(Ok(true)) => self.save_notice(&format!("回放已保存 · {}", art::clock(duration)), false),
                Ok(Ok(false)) => self.save_notice("回放已保存，但声音编码失败", true),
                _ => self.save_notice("保存失败，请检查目录和磁盘空间", true),
            }
        }
    }
    unsafe fn play(&mut self, index: usize, immediate: bool) -> Ui<()> {
        if !self.dial.active || self.review.is_some() || index >= self.dial.count() {
            return Ok(());
        }
        if immediate {
            self.opened_at = now();
            self.frozen = self.recorder.as_ref().unwrap().snapshot(self.opened_at);
            self.dial.available = self.frozen.duration();
        }
        if !self.dial.allowed(index) {
            return Ok(());
        }
        let clip = std::mem::take(&mut self.frozen).tail(DURATIONS[index]);
        let device = self.recorder.as_ref().and_then(Recorder::device).ok_or("录制设备已关闭。")?;
        self.hidden_before_play();
        match Review::new(self.bounds, self.scale, clip, device) {
            Ok(r) => {
                self.review = Some(r);
                Ok(())
            }
            Err(e) => {
                self.end_review();
                Err(e)
            }
        }
    }
    unsafe fn hidden_before_play(&mut self) {
        self.reveal(false);
        KillTimer(self.charm.0, 1);
        KillTimer(self.charm.0, 3);
        self.visible = false;
        self.fade = 0.;
        self.animation = 0;
        self.dial.note.clear();
        self.note_until = 0;
        self.frozen = Clip::default();
        self.dial.open = 0.;
        self.dial.hovered = false;
        self.dial.hot = 0;
        self.tracking = false;
        self.anchor = None;
        self.open = false;
    }
    unsafe fn end_review(&mut self) {
        self.review = None;
        self.last_inside = now();
        self.wake();
    }
    unsafe fn click(&mut self, which: i32) -> Ui<()> {
        if self.review.is_some() || self.setup.is_some() || self.dial.loading || self.dial.paused {
            return Ok(());
        }
        match which {
            // 没在录制时，点一下宝石就开始。
            1 if self.owner.is_null() => self.action = Action::Arm,
            1 => self.toggle(!self.open, false),
            10..=14 => self.play((which - 10) as usize, false)?,
            _ => {}
        }
        Ok(())
    }
    fn status(&self) -> String {
        let Some(rec) = self.recorder.as_ref().filter(|_| self.dial.active) else { return self.state().into() };
        let (rate, time) = (rec.load().rate, art::clock(rec.meter().available));
        if rate < self.dial.profile.fps() {
            format!("可回看 {time} · 已自动降到 {rate} 帧")
        } else {
            format!("正在录制 · 可回看 {time}")
        }
    }
    unsafe fn open_menu(&mut self) -> Ui<()> {
        if let Some(r) = &self.review {
            SetForegroundWindow(r.screen.0);
            return Ok(());
        }
        if let Some(s) = &self.setup {
            s.focus();
            return Ok(());
        }
        let available = self.recorder.as_ref().map_or(0, |r| r.meter().available);
        let status = self.status();
        let hint = if self.shortcut && !resident::direct_save() {
            resident::hotkey().name()
        } else {
            String::new()
        };
        let entries = panel::entries(!self.owner.is_null(), self.dial.active && available >= SECOND, &hint);
        self.menu = None;
        self.menu = Some(Menu::new(&mut self.kit, entries, status, self.dial.active)?);
        if let (Some(m), true) = (&mut self.menu, self.dial.active) {
            m.stats = self.gauge.text.clone();
        }
        Ok(())
    }
    unsafe fn choose(&mut self, id: usize) -> Ui<()> {
        match id {
            panel::REPLAY => self.play(0, true)?,
            panel::TOGGLE if self.owner.is_null() => self.action = Action::Arm,
            panel::TOGGLE => self.action = Action::Stop,
            panel::FOLDER => open_folder(),
            panel::SETUP => {
                self.toggle(false, false);
                self.hotkeys(false);
                let s = self.settings();
                let setup = Setup::new(&mut self.kit, s, false);
                if setup.is_err() {
                    self.hotkeys(self.dial.active);
                }
                self.setup = Some(setup?);
            }
            panel::UPDATE if update::ready().is_some() => self.action = Action::Restart,
            panel::UPDATE => {
                update::start(self.charm.0, true);
                self.notify("正在检查更新", 60 * SECOND);
            }
            panel::EXIT => self.action = Action::Quit,
            _ => {}
        }
        Ok(())
    }
    unsafe fn configure(&mut self, outcome: Outcome) -> Ui<()> {
        let first = self.setup.as_ref().is_some_and(Setup::is_first);
        match outcome {
            Outcome::Stay => {}
            Outcome::Cancel => {
                self.setup = None;
                // 首次设置没有完成就关闭，等于不打算使用，直接退出，不在后台留下任何东西。
                if first {
                    self.action = Action::Quit;
                }
                self.hotkeys(self.dial.active);
                self.tray(NIM_MODIFY);
                self.wake();
            }
            Outcome::Done(s) => {
                self.setup = None;
                let old = self.dial.profile;
                self.dial.profile = s.profile;
                self.dock = s.dock;
                self.dial.tuck = 0.;
                self.last_inside = now();
                self.layout(Some(self.position))?;
                self.shield(!self.owner.is_null() && !resident::visible());
                if first {
                    self.action = Action::Arm;
                } else if self.recorder.is_some() && (old.quality, old.seconds) != (s.profile.quality, s.profile.seconds) {
                    // 画质和时长决定缓存结构，更改后重新开始录制。
                    self.pause();
                    self.start_if_ready()?;
                }
                if let Some(rec) = &mut self.recorder {
                    rec.set_sound(resident::sound());
                }
                self.hotkeys(self.dial.active);
                self.tray(NIM_MODIFY);
                self.wake();
            }
        }
        Ok(())
    }
    unsafe fn timer(&mut self, id: usize) -> Ui<()> {
        let t = now();
        match id {
            1 => self.animate(t),
            2 => {
                if let Err(e) = self.check_capture(t) {
                    self.action = Action::Stop;
                    return Err(e);
                }
            }
            4 => self.poll_save(),
            3 if self.open => {
                if let Some(rec) = &self.recorder {
                    if self.dial.available < 10 * SECOND
                        && rec.meter().available / SECOND > self.dial.available / SECOND
                    {
                        self.frozen = rec.snapshot(t);
                        self.dial.available = self.frozen.duration();
                    }
                }
                let inside = self.hit() != 0 || self.pressed != 0;
                if inside {
                    self.opened_at = self.opened_at.max(t - 2 * SECOND);
                }
                // 鼠标离开数秒后自动收起。
                if t - self.opened_at > 5 * SECOND {
                    self.toggle(false, false);
                }
            }
            _ => {}
        }
        Ok(())
    }
    pub unsafe fn handle(&mut self, w: HWND, msg: u32, wp: usize, lp: isize) -> Ui<Option<isize>> {
        let h = self.charm.0;
        if w != h {
            return self.child(w, msg, wp, lp);
        }
        if self.taskbar != 0 && msg == self.taskbar {
            self.tray(NIM_ADD);
            return Ok(Some(0));
        }
        match msg {
            OPEN => self.summon()?,
            // 自动检查只在后台进行，不弹提示；手动检查才告诉用户结果。
            UPDATED if lp == 0 => {}
            UPDATED => {
                let text = match wp {
                    update::LATEST => "已经是最新版本",
                    update::READY => "新版本已下载，右键可重启更新",
                    update::READONLY => "软件所在文件夹不能写入，无法更新",
                    update::BROKEN => "更新文件有误，请稍后再试",
                    _ => "连不上更新服务器，请稍后再试",
                };
                self.notify(text, 5 * SECOND);
            }
            WM_TIMER => self.timer(wp)?,
            WM_NCHITTEST => {
                return Ok(Some(if self.pressed == 0 && self.hit() == 0 {
                    HTTRANSPARENT as isize
                } else {
                    HTCLIENT as isize
                }))
            }
            WM_SETCURSOR => {
                SetCursor(LoadCursorW(null_mut(), if self.dragged { IDC_SIZEALL } else { IDC_HAND }));
                return Ok(Some(1));
            }
            WM_MOUSEMOVE => {
                let p = cursor();
                if self.pressed == 1 && wp & MK_LBUTTON as usize != 0 {
                    self.dragged |= (p.x - self.down.x).abs() + (p.y - self.down.y).abs() > 6;
                    if self.dragged {
                        if self.open {
                            self.toggle(false, true);
                        }
                        self.anchor = None;
                        self.dial.tuck = 0.;
                        self.layout(Some(POINT { x: p.x - self.offset.x, y: p.y - self.offset.y }))?;
                        self.show();
                        return Ok(Some(0));
                    }
                }
                if !self.tracking {
                    track(h);
                    self.tracking = true;
                }
                let hit = self.hit();
                if !self.dial.hovered || hit != self.dial.hot {
                    self.dial.hovered = true;
                    self.dial.hot = hit;
                    if !self.open {
                        if let Some(rec) = &self.recorder {
                            self.dial.available = rec.meter().available;
                        }
                    }
                    self.wake();
                }
            }
            WM_MOUSELEAVE => {
                self.tracking = false;
                if !self.dragged {
                    self.dial.hovered = false;
                    self.dial.hot = 0;
                    self.wake();
                }
            }
            WM_LBUTTONDOWN => {
                self.pressed = self.hit();
                if self.pressed != 0 {
                    self.down = cursor();
                    let c = self.centre();
                    self.offset = POINT { x: self.down.x - c.x, y: self.down.y - c.y };
                    self.dragged = false;
                    SetCapture(h);
                }
            }
            WM_LBUTTONUP => {
                let (id, moved) = (self.pressed, self.dragged);
                self.pressed = 0;
                self.dragged = false;
                if GetCapture() == h {
                    ReleaseCapture();
                }
                if moved {
                    self.remember()?;
                    self.wake();
                } else if id != 0 && self.hit() == id {
                    self.click(id)?;
                }
            }
            WM_CAPTURECHANGED => {
                self.pressed = 0;
                self.dragged = false;
            }
            WM_RBUTTONUP => self.open_menu()?,
            WM_HOTKEY if wp == KEY as usize && self.shortcut => {
                if resident::direct_save() {
                    self.direct_save();
                } else {
                    self.play(0, true)?;
                }
            }
            WM_HOTKEY if wp == SUMMON as usize => self.summon()?,
            TRAY => match lp as u32 {
                WM_RBUTTONUP => self.open_menu()?,
                WM_LBUTTONUP => {
                    PostMessageW(h, OPEN, 0, 0);
                }
                _ => {}
            },
            WM_CLOSE => self.action = Action::Quit,
            WM_DISPLAYCHANGE if self.owner.is_null() => {
                self.layout(Some(self.position))?;
                self.toggle(false, true);
            }
            // 分辨率变化时录制继续，之前的内容保留。显示器真的换了才重新开始。
            WM_DISPLAYCHANGE => {
                if resident::display(self.monitor).as_deref() == Some(&self.screen_name) {
                    self.layout(Some(self.position))?;
                    self.toggle(false, true);
                } else {
                    self.pause();
                }
            }
            _ => return Ok(None),
        }
        Ok(Some(0))
    }
    // 菜单、设置页与回看窗口的消息。
    unsafe fn child(&mut self, w: HWND, msg: u32, wp: usize, lp: isize) -> Ui<Option<isize>> {
        if self.toast.as_ref().is_some_and(|toast| toast.0 == w) {
            return Ok(None);
        }
        let ours = matches!(
            msg,
            WM_TIMER
                | WM_MOUSEWHEEL
                | WM_KEYDOWN
                | WM_CLOSE
                | WM_RBUTTONUP
                | WM_LBUTTONDOWN
                | WM_LBUTTONUP
                | WM_MOUSEMOVE
                | WM_MOUSELEAVE
                | WM_CAPTURECHANGED
                | WM_ACTIVATE
                | PICKED
                | TICK
        );
        let done = if msg == WM_ACTIVATE { None } else { Some(0) };
        if self.menu.as_ref().is_some_and(|m| m.window.0 == w) {
            if !ours {
                return Ok(None);
            }
            if let Some(id) = self.menu.as_mut().unwrap().handle(&mut self.kit, msg, wp, lp) {
                self.menu = None;
                self.choose(id)?;
            }
            return Ok(done);
        }
        if self.setup.as_ref().is_some_and(|s| s.window.0 == w) {
            // 带 Alt 的组合键走系统按键消息，指定快捷键时也要收下。
            let typed = matches!(msg, WM_SYSKEYDOWN | WM_SYSCHAR) && self.setup.as_ref().unwrap().listening;
            if !ours && !typed {
                return Ok(None);
            }
            let outcome = self.setup.as_mut().unwrap().handle(&mut self.kit, msg, wp, lp);
            self.configure(outcome)?;
            return Ok(done);
        }
        if let Some(r) = self.review.as_mut() {
            if msg == WM_SETCURSOR {
                if let Some(shape) = r.cursor_for(w) {
                    SetCursor(LoadCursorW(null_mut(), shape));
                    return Ok(Some(1));
                }
            }
            if ours {
                match r.handle(w, msg, wp, lp) {
                    Ok(true) => self.end_review(),
                    Ok(false) => {}
                    Err(e) => {
                        self.end_review();
                        return Err(e);
                    }
                }
                return Ok(done);
            }
        }
        Ok(None)
    }
}
impl Drop for App {
    fn drop(&mut self) {
        unsafe {
            let h = self.charm.0;
            self.charm.hide();
            for id in 1..=4 {
                KillTimer(h, id);
            }
            self.hotkeys(false);
            if self.subscribed {
                WTSUnRegisterSessionNotification(h);
            }
            self.tray(NIM_DELETE);
            self.menu = None;
            self.setup = None;
            self.review = None;
            self.toast = None;
            self.skin = None;
            self.recorder = None;
            if let Some((task, _)) = self.saving.take() {
                let _ = task.join();
            }
        }
    }
}

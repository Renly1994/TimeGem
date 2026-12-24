use crate::{
    art::{self, ease, Bar},
    audio::{Motion, Voice},
    codec::Media,
    paint::Canvas,
    grab,
    play::{Player, Thumbs, WORKLOAD},
    stage::{Scene, Stage},
    video::{now, Clip, SECOND},
    win::*,
};
use std::{mem::size_of, ptr::null_mut};
use windows::Win32::Graphics::Direct3D11::ID3D11Device;
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    UI::{Controls::WM_MOUSELEAVE, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

// 开场编排（秒）：火花圈撑开 → 铺成画面 → 法阵亮起 → 时光倒流 → 法阵散去。
const SPREAD: f32 = 1.0;
const SETTLE: f32 = 1.5;
const REWIND: f32 = 1.75;
const REWOUND: f32 = REWIND + 3.9;
const OPENED: f32 = REWOUND + 0.75;
// 收场与开场用时相同：画面收成火圈，火圈再缩小熄灭。
const CLOSED: f32 = SETTLE;
// 画面四周留给火花和投影的空间（设计单位）。
const MARGIN: f32 = 130.;

// 倒流进度与瞬时速度：缓慢起步，中段最快，落定前再放慢。
fn glide(u: f64) -> (f64, f64) {
    (u * u * u * (u * (u * 6. - 15.) + 10.), 30. * u * u * (1. - u) * (1. - u))
}
fn rewound(t: f32) -> (f32, f32) {
    let (progress, speed) = glide(((t - REWIND) / (REWOUND - REWIND)).clamp(0., 1.) as f64);
    (progress as f32, speed as f32)
}
fn ramp(t: f32, from: f32, to: f32) -> f32 {
    ease((t - from) / (to - from))
}

// 开场某一时刻的场景。画面尺寸相关的字段由调用者填写。
fn opening(t: f32, short: f32) -> Scene {
    let u = (t / SPREAD).clamp(0., 1.);
    let grow = 1. - (1. - u).powi(3);
    let (progress, speed) = rewound(t);
    let gone = ramp(t, REWOUND, OPENED - 0.1);
    let drift = (t - SPREAD).max(0.);
    Scene {
        time: t,
        radius: short * 0.47 * grow,
        morph: ramp(t, SPREAD - 0.1, SETTLE),
        fire: 1. - ramp(t, SETTLE - 0.1, SETTLE + 0.9),
        spell: ramp(t, SPREAD - 0.2, REWIND) * (1. - gone),
        // 所有环逆时针回拨，八角星反向咬合，如同钟表机芯倒转。
        spin: [progress * 9. - drift * 0.12, 0.4 - progress * 5. + drift * 0.08, progress * 13. - drift * 0.2],
        speed: -speed,
        bloom: 0.82 + 0.18 * ramp(t, SPREAD - 0.2, REWIND) + gone * 0.9,
        shade: 1.,
        rest: 1. - ramp(t, REWIND - 0.2, REWIND + 0.3) + ramp(t, REWOUND, REWOUND + 0.45),
        ..Default::default()
    }
}
fn closing(t: f32, short: f32) -> Scene {
    let shut = CLOSED - SPREAD;
    let u = ((t - shut) / SPREAD).clamp(0., 1.);
    Scene {
        time: t + 20.,
        radius: short * 0.47 * (1. - u * u),
        morph: 1. - ramp(t, 0., shut + 0.1),
        fire: ramp(t, 0., 0.35) * (1. - ramp(t, CLOSED - 0.08, CLOSED)),
        bloom: 1.,
        shade: 1.,
        rest: 1.,
        ..Default::default()
    }
}

// 可选的播放速度。
const SPEEDS: [f64; 5] = [0.25, 0.5, 1., 1.5, 2.];

fn decode_error(e: windows::core::Error) -> String {
    format!("无法播放这段录像。{}（{:08X}）", e.message(), e.code().0)
}
fn seconds(t: i64) -> f32 {
    t as f32 / SECOND as f32
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Opening(i64),
    Playing,
    Closing(i64),
}

pub struct Review {
    // 先释放交换链和解码器，再销毁承载它们的窗口。
    stage: Stage,
    player: Player,
    thumbs: Option<Thumbs>,
    _media: Media,
    voice: Voice,
    // 特效画布铺在最上层但不接收鼠标；screen 是与画面等大的透明输入层。
    canvas: Window,
    hud: Window,
    // 进度条上方的缩略图。
    peek: Option<(Window, Canvas, Option<(usize, i64, i32)>)>,
    pub screen: Window,
    pub clip: Clip,
    work: RECT,
    rect: RECT,
    scale: f32,
    compact: bool,
    phase: Phase,
    bar: Canvas,
    hot: i32,
    scrubbing: bool,
    press: Option<(POINT, POINT)>,
    moved: bool,
    pub paused: bool,
    pub position: i64,
    start: i64,
    speed: f64,
    // 要保存的范围。
    trim: (i64, i64),
    // 正在拖动哪一枚裁剪三角。
    pinching: i32,
    marks: Vec<i64>,
    // 鼠标在轨道上的位置。
    over: Option<f32>,
    // 开场与收场的快慢。
    pace: f32,
    ticked: i64,
    last_draw: i64,
    // 手动拨动时间时，法阵随之显现并转动。
    touched: i64,
    aura: f32,
    turn: f32,
    pull: f32,
    saving: Option<SaveTask>,
    ticker: Option<Ticker>,
    tip: String,
    link: bool,
    expire: i64,
}

unsafe fn work_area(bounds: RECT) -> RECT {
    let monitor = MonitorFromRect(&bounds, MONITOR_DEFAULTTONEAREST);
    let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as _, ..Default::default() };
    if GetMonitorInfoW(monitor, &mut mi) == 0 {
        bounds
    } else {
        mi.rcWork
    }
}

impl Review {
    pub unsafe fn new(bounds: RECT, scale: f32, clip: Clip, device: ID3D11Device) -> Ui<Self> {
        if clip.frames.is_empty() || clip.duration() == 0 {
            return Err("还没有可回看的画面。".into());
        }
        let media = Media::init().map_err(decode_error)?;
        let work = work_area(bounds);
        let (ww, wh) = (work.right - work.left, work.bottom - work.top);
        let scale = scale.min(ww as f32 / 900.).min(wh as f32 / 600.).max(0.5);
        let seed = RECT { left: work.left, top: work.top, right: work.left + 2, bottom: work.top + 2 };
        let screen =
            Window::new(REVIEW, WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED, WS_POPUP, null_mut(), seed)?;
        let through = OVERLAY | WS_EX_TRANSPARENT | WS_EX_NOREDIRECTIONBITMAP;
        let canvas = Window::new(REVIEW, through, WS_POPUP, screen.0, seed)?;
        SetLayeredWindowAttributes(canvas.0, 0, 255, LWA_ALPHA);
        let hud = Window::new(REVIEW, OVERLAY, WS_POPUP, screen.0, RECT::default())?;
        let private = !crate::resident::visible();
        for w in [&screen, &canvas, &hud] {
            w.shield(private);
        }
        let end = clip.duration();
        let mode = crate::resident::rewind();
        let pace = [1., 2.6, 3.][mode as usize];
        let mut player = Player::new(&clip, device, (WORKLOAD as f64 / pace as f64) as u64).map_err(decode_error)?;
        player.render(&clip, end).map_err(decode_error)?;
        let stage = Stage::new(canvas.0 as isize, player.device(), 2, 2).map_err(decode_error)?;
        let mut r = Self {
            stage,
            player,
            thumbs: None,
            _media: media,
            voice: Voice::new(&clip, glide),
            canvas,
            hud,
            peek: None,
            screen,
            marks: clip.changes(12),
            clip,
            work,
            rect: RECT::default(),
            scale,
            compact: false,
            phase: Phase::Opening(now()),
            bar: Canvas::default(),
            hot: 0,
            scrubbing: false,
            press: None,
            moved: false,
            paused: false,
            position: end,
            start: now(),
            speed: 1.,
            trim: (0, end),
            pinching: 0,
            over: None,
            pace,
            ticked: now(),
            last_draw: 0,
            touched: 0,
            aura: 0.,
            turn: 0.,
            pull: 0.,
            saving: None,
            ticker: None,
            tip: String::new(),
            link: false,
            expire: 0,
        };
        r.geometry(POINT { x: (work.left + work.right) / 2, y: (work.top + work.bottom) / 2 })?;
        if mode == 2 {
            r.begin()?;
        } else {
            r.phase = Phase::Opening(now());
            r.draw()?;
        }
        r.screen.show();
        r.canvas.show();
        SetForegroundWindow(r.screen.0);
        SetFocus(r.screen.0);
        r.ticker = Some(Ticker::start(r.screen.0));
        Ok(r)
    }

    // 画面占工作区约七成（F 键切换小窗约四成），保持录像比例，并给控制条留出位置。
    unsafe fn geometry(&mut self, center: POINT) -> Ui<()> {
        let (ww, wh) = ((self.work.right - self.work.left) as f32, (self.work.bottom - self.work.top) as f32);
        let s = self.scale;
        let k = if self.compact { 0.42 } else { 0.72 };
        let (cw, ch) = (self.clip.width as f32, self.clip.height as f32);
        let fit = (ww * k / cw).min((wh - (art::BAR_H + 60.) * s) * if self.compact { 0.5 } else { 0.9 } / ch);
        let (w, h) = ((cw * fit).round() as i32, (ch * fit).round() as i32);
        let extra = ((art::BAR_H + 10.) * s) as i32;
        let m = (16. * s) as i32;
        let left = (center.x - w / 2).min(self.work.right - m - w).max(self.work.left + m);
        let top = (center.y - (h + extra) / 2).min(self.work.bottom - extra - h).max(self.work.top + m);
        self.rect = RECT { left, top, right: left + w, bottom: top + h };
        let pad = (MARGIN * s) as i32 * 2;
        self.stage.resize((w + pad) as u32, (h + pad) as u32).map_err(decode_error)?;
        // 透明度 1/255 的整面填充：肉眼不可见，但能接收鼠标。
        let mut glass = Canvas::default();
        glass.paint(w, h, (0., 0.), 1., |p| p.fill_round(0., 0., w as f32, h as f32, 10. * s, 0x01000000));
        glass.show(self.screen.0, left, top, 255);
        self.place();
        Ok(())
    }
    unsafe fn place(&self) {
        let r = self.rect;
        let m = (MARGIN * self.scale) as i32;
        let keep = SWP_NOACTIVATE | SWP_NOZORDER;
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        SetWindowPos(self.screen.0, null_mut(), r.left, r.top, 0, 0, keep | SWP_NOSIZE);
        SetWindowPos(self.canvas.0, null_mut(), r.left - m, r.top - m, w + 2 * m, h + 2 * m, keep);
        let bw = (art::BAR_W * self.scale).ceil() as i32;
        let y = r.bottom + (10. * self.scale) as i32;
        SetWindowPos(self.hud.0, null_mut(), (r.left + r.right - bw) / 2, y, 0, 0, keep | SWP_NOSIZE);
    }

    fn draw(&mut self) -> Ui<()> {
        let t = now();
        let (w, h) = ((self.rect.right - self.rect.left) as f32, (self.rect.bottom - self.rect.top) as f32);
        let mut scene = match self.phase {
            Phase::Opening(at) => opening(seconds(t - at) * self.pace, w.min(h)),
            Phase::Closing(at) => closing(seconds(t - at) * self.pace, w.min(h)),
            Phase::Playing => Scene { morph: 1., bloom: 0.9, shade: 1., rest: 1., ..Default::default() },
        };
        if self.phase == Phase::Playing {
            scene.time = seconds(t - self.touched).min(1000.);
            // 拨动时以看清画面为主，法阵只透出一半。
            scene.spell = self.aura * 0.5;
            scene.spin = [self.turn, 0.4 - self.turn * 0.6, self.turn * 1.5];
            scene.speed = self.pull * self.aura;
        }
        let m = ((MARGIN * self.scale) as i32) as f32;
        scene.size = [w + 2. * m, h + 2. * m];
        scene.scale = self.scale;
        scene.video = [m, m, w, h];
        let progress = match self.phase {
            Phase::Opening(at) => rewound(seconds(t - at) * self.pace).0,
            _ => 1.,
        };
        let pair = if scene.rest < 1. { self.player.moment(progress) } else { None };
        match pair {
            Some((_, _, k)) => scene.blend = k,
            None => scene.rest = 1.,
        }
        let pair = pair.map(|(a, b, _)| (a, b));
        unsafe { self.stage.draw(&scene, &self.player.sharp, pair) }.map_err(decode_error)
    }
    fn hud(&mut self) {
        self.last_draw = now();
        let alpha = match self.phase {
            Phase::Opening(at) => ramp(seconds(self.last_draw - at) * self.pace, SETTLE - 0.3, SETTLE + 0.2),
            Phase::Closing(at) => 1. - (seconds(self.last_draw - at) / 0.2).clamp(0., 1.),
            Phase::Playing => 1.,
        };
        let total = self.clip.duration().max(1) as f32;
        let part = |t: i64| t as f32 / total;
        let marks: Vec<_> = self.marks.iter().map(|&t| part(t)).collect();
        let bar = Bar {
            position: self.position,
            total: self.clip.duration(),
            paused: self.paused,
            rewinding: matches!(self.phase, Phase::Opening(_)),
            hot: self.hot,
            tip: &self.tip,
            link: self.link,
            alpha,
            speed: self.speed,
            trim: self.range(),
            marks: &marks,
        };
        art::controls(&mut self.bar, self.scale, &bar);
        unsafe {
            let mut r = RECT::default();
            GetWindowRect(self.hud.0, &mut r);
            self.bar.show(self.hud.0, r.left, r.top, 255);
            if alpha > 0. && IsWindowVisible(self.hud.0) == 0 {
                self.hud.show();
            }
        }
    }
    fn say(&mut self, tip: String, link: bool, stay: i64) {
        self.tip = tip;
        self.link = link;
        self.expire = now() + stay * SECOND;
        self.hud();
    }

    // 让声音跟上画面：倒流时倒放，播放时正放，暂停和拨动时安静。
    fn sing(&self) {
        let (motion, fade) = match self.phase {
            Phase::Opening(at) => {
                let t = |s: f32| at + (s / self.pace * SECOND as f32) as i64;
                (Motion::Rewind(t(REWIND), t(REWOUND)), 10)
            }
            Phase::Playing if !self.paused && !self.scrubbing => (Motion::Forward(self.start, self.speed), 10),
            Phase::Playing => (Motion::Silent, 10),
            Phase::Closing(_) => (Motion::Silent, 400),
        };
        self.voice.set(motion, fade);
    }
    // 结束开场，从头播放。
    fn begin(&mut self) -> Ui<()> {
        self.phase = Phase::Playing;
        self.player.finish_rewind();
        self.jump(0)
    }
    fn jump(&mut self, position: i64) -> Ui<()> {
        self.position = position.clamp(0, self.clip.duration());
        if self.position == self.clip.duration() {
            self.paused = true;
        }
        self.player.render(&self.clip, self.position).map_err(decode_error)?;
        self.sync();
        self.sing();
        self.draw()?;
        self.hud();
        Ok(())
    }
    // 用户拨动时间：向过去拨，法阵逆时针转；向未来拨则相反。
    fn seek(&mut self, position: i64) -> Ui<()> {
        if let Phase::Opening(_) = self.phase {
            return self.begin();
        }
        let delta = seconds(position.clamp(0, self.clip.duration()) - self.position);
        if delta.abs() > 0.001 {
            self.touched = now();
            self.turn -= delta.clamp(-3., 3.) * 0.45;
            self.pull = (self.pull * 0.6 + delta.signum() * 0.5).clamp(-1., 1.);
        }
        self.jump(position)
    }
    fn pause(&mut self) -> Ui<()> {
        if let Phase::Opening(_) = self.phase {
            return self.begin();
        }
        self.paused = !self.paused;
        // 停在末尾时再按播放，从头（或裁剪的起点）开始。
        let end = self.position >= self.clip.duration() || self.trimmed() && self.position == self.trim.1;
        self.jump(if end && !self.paused { self.trim.0 } else { self.position })
    }
    // 由当前位置和速度反推起始时刻。
    fn sync(&mut self) {
        self.start = now() - (self.position as f64 / self.speed) as i64;
    }
    fn trimmed(&self) -> bool {
        self.trim != (0, self.clip.duration())
    }
    fn range(&self) -> (f32, f32) {
        if !self.trimmed() {
            return (0., 1.);
        }
        let total = self.clip.duration().max(1) as f32;
        (self.trim.0 as f32 / total, self.trim.1 as f32 / total)
    }
    // 设定要保存的起点或终点，至少留下五分之一秒。
    fn pinch(&mut self, which: i32, position: i64) {
        const LEAST: i64 = SECOND / 5;
        let total = self.clip.duration();
        if total <= LEAST {
            return;
        }
        if which == art::FROM {
            self.trim.0 = position.clamp(0, self.trim.1 - LEAST);
        } else {
            self.trim.1 = position.clamp(self.trim.0 + LEAST, total);
        }
        self.hud();
    }
    fn faster(&mut self, step: i32, wrap: bool) {
        let n = SPEEDS.len() as i32;
        let i = SPEEDS.iter().position(|&s| s == self.speed).unwrap_or(2) as i32 + step;
        let i = if wrap { i.rem_euclid(n) } else { i.clamp(0, n - 1) };
        self.speed = SPEEDS[i as usize];
        self.sync();
        self.sing();
        self.hud();
    }
    // 前后移动一帧，并停在那里。
    fn step(&mut self, forward: bool) -> Ui<()> {
        if let Phase::Opening(_) = self.phase {
            self.begin()?;
        }
        self.paused = true;
        let at = self.clip.start + self.position;
        let frames = &self.clip.frames;
        let n = frames.partition_point(|f| f.time <= at);
        let target = if forward { frames.get(n) } else { n.checked_sub(2).and_then(|i| frames.get(i)) };
        let Some(t) = target.map(|f| f.time - self.clip.start).filter(|t| *t >= 0) else { return Ok(()) };
        self.jump(t)
    }
    fn copy(&mut self) -> Ui<()> {
        if let Phase::Opening(_) = self.phase {
            self.begin()?;
        }
        let shot = self.player.shot().map_err(decode_error)?;
        let done = grab::copy_image(self.screen.0, &shot);
        self.say(done.map_or_else(|e| e, |_| "已复制当前画面，可直接粘贴".into()), false, 3);
        Ok(())
    }
    // 鼠标停在轨道上时，在上方显示那一刻的画面。
    unsafe fn preview(&mut self) {
        let wanted = self.over.filter(|_| self.phase == Phase::Playing && self.tip.is_empty());
        let Some(x) = wanted else {
            if let Some((w, _, shown)) = &mut self.peek {
                if shown.take().is_some() {
                    w.hide();
                }
            }
            return;
        };
        let k = ((x - art::TRACK.0) / (art::TRACK.1 - art::TRACK.0)).clamp(0., 1.);
        let at = (k as f64 * self.clip.duration() as f64) as i64;
        let thumbs = self.thumbs.get_or_insert_with(|| Thumbs::new(self.clip.clone(), self.player.device().clone()));
        let Some((key, shot)) = thumbs.at(&self.clip, at) else { return };
        let mark = (key, at / SECOND, (x * self.scale) as i32);
        if self.peek.is_none() {
            let style = OVERLAY | WS_EX_TRANSPARENT;
            let Ok(w) = Window::new(REVIEW, style, WS_POPUP, self.hud.0, RECT::default()) else { return };
            w.shield(!crate::resident::visible());
            self.peek = Some((w, Canvas::default(), None));
        }
        let Some((w, canvas, shown)) = &mut self.peek else { return };
        if *shown == Some(mark) {
            return;
        }
        let (tw, th) = art::thumbnail(canvas, self.scale, shot, &art::clock(at));
        let mut r = RECT::default();
        GetWindowRect(self.hud.0, &mut r);
        let left = r.left + ((art::track_x(k) - tw * 0.5) * self.scale) as i32;
        canvas.show(w.0, left, r.top + ((art::EDGE - th + 4.) * self.scale) as i32, 255);
        if shown.is_none() {
            w.show();
        }
        *shown = Some(mark);
    }
    fn close(&mut self) {
        if !matches!(self.phase, Phase::Closing(_)) {
            self.phase = Phase::Closing(now());
            self.scrubbing = false;
            self.press = None;
        }
    }
    unsafe fn resize(&mut self) -> Ui<()> {
        self.compact = !self.compact;
        self.geometry(POINT {
            x: (self.rect.left + self.rect.right) / 2,
            y: (self.rect.top + self.rect.bottom) / 2,
        })?;
        self.draw()?;
        self.hud();
        Ok(())
    }
    fn save(&mut self) {
        if self.saving.is_some() {
            return;
        }
        self.saving = save_clip(self.clip.clone().cut(self.trim.0, self.trim.1));
        self.say(if self.saving.is_some() { "正在保存…" } else { "无法启动保存，请重试" }.into(), false, 4);
    }
    fn tick(&mut self) -> Ui<bool> {
        let t = now();
        // 以 1/64 秒为一拍，动画快慢与刷新率无关。
        let elapsed = (t - self.ticked).clamp(0, SECOND / 10);
        let beats = elapsed as f32 * 64. / SECOND as f32;
        self.ticked = t;
        self.sing();
        match self.phase {
            Phase::Opening(at) => {
                let s = seconds(t - at) * self.pace;
                if s >= OPENED {
                    self.begin()?;
                    return Ok(false);
                }
                let progress = rewound(s).0;
                if s < REWOUND {
                    self.player.prepare(&self.clip, (elapsed * 2 / 5).clamp(SECOND / 500, SECOND / 160)).map_err(decode_error)?;
                } else {
                    // 倒流到头，换上起点的原始清晰度画面。
                    self.player.render(&self.clip, 0).map_err(decode_error)?;
                }
                self.position = (self.clip.duration() as f64 * (1. - progress as f64)) as i64;
                self.draw()?;
                if s > SETTLE - 0.3 {
                    self.hud();
                }
                return Ok(false);
            }
            Phase::Closing(at) => {
                if seconds(t - at) * self.pace >= CLOSED {
                    return Ok(true);
                }
                self.draw()?;
                self.hud();
                return Ok(false);
            }
            Phase::Playing => {}
        }
        let mut refresh = false;
        unsafe { self.preview() };
        if self.saving.as_ref().is_some_and(SaveTask::is_finished) {
            if let Ok(Ok(complete)) = self.saving.take().unwrap().join() {
                let place = folder().map(|f| f.display().to_string()).unwrap_or_default();
                let note = if complete { "已保存到" } else { "已保存，但没有声音：" };
                self.say(format!("{note} {place}"), true, 6);
            } else {
                self.say("保存失败，请检查磁盘空间和保存位置".into(), false, 6);
            }
        } else if self.saving.is_none() && !self.tip.is_empty() && t >= self.expire {
            self.tip.clear();
            self.link = false;
            refresh = true;
        }
        let mut changed = false;
        if !self.paused && !self.scrubbing {
            // 裁剪过的片段播到终点就停，方便检查；从终点之后开始播放则不受限制。
            let end = if self.position < self.trim.1 { self.trim.1 } else { self.clip.duration() };
            self.position = (((t - self.start) as f64 * self.speed) as i64).clamp(0, end);
            changed = self.player.render(&self.clip, self.position).map_err(decode_error)?;
            if self.position == end {
                self.paused = true;
                refresh = true;
            }
            // 长片段的进度条移动很慢，按像素距离限速重绘。
            let interval = (self.clip.duration() as f32 / ((art::TRACK.1 - art::TRACK.0) * self.scale)) as i64;
            refresh |= t - self.last_draw >= interval.clamp(SECOND / 20, SECOND / 2);
        }
        let target = if self.touched != 0 && seconds(t - self.touched) < 0.35 { 1. } else { 0. };
        if self.aura > 0.004 || target > 0. {
            let rate: f32 = if target > self.aura { 0.78 } else { 0.93 };
            self.aura += (target - self.aura) * (1. - rate.powf(beats));
            self.pull *= 0.94f32.powf(beats);
            if target == 0. && self.aura < 0.01 {
                self.aura = 0.;
            }
            changed = true;
        }
        if changed {
            self.draw()?;
        }
        if refresh {
            self.hud();
        }
        Ok(false)
    }
    fn moment(&self, x: f32) -> i64 {
        let t = ((x - art::TRACK.0) / (art::TRACK.1 - art::TRACK.0)).clamp(0., 1.);
        (t as f64 * self.clip.duration() as f64).round() as i64
    }
    fn scrub(&mut self, x: f32) -> Ui<()> {
        self.over = Some(x);
        self.seek(self.moment(x))
    }
    fn snap(&self, x: f32) -> i64 {
        nearest(&self.marks, self.clip.duration(), x).unwrap_or_else(|| self.moment(x))
    }
    fn beat(&mut self) -> Ui<bool> {
        let result = self.tick();
        let calm = self.phase == Phase::Playing
            && (self.paused || self.scrubbing)
            && self.aura == 0.
            && self.over.is_none()
            && self.saving.is_none();
        if let Some(t) = &self.ticker {
            t.done(calm);
        }
        result
    }
    pub fn cursor_for(&self, w: HWND) -> Option<windows_sys::core::PCWSTR> {
        if w == self.hud.0 && self.hot != 0 {
            Some(IDC_HAND)
        } else if w == self.screen.0 && self.moved {
            Some(IDC_SIZEALL)
        } else {
            None
        }
    }
    pub unsafe fn handle(&mut self, w: HWND, msg: u32, wp: usize, lp: isize) -> Ui<bool> {
        if let Phase::Closing(at) = self.phase {
            return match msg {
                TICK => self.beat(),
                // 收场途中再点一下就直接结束；略过双击关闭按钮带来的第二下。
                WM_LBUTTONDOWN => Ok(seconds(now() - at) > 0.5),
                _ => Ok(false),
            };
        }
        let x = (lp as i16) as f32 / self.scale;
        let y = ((lp >> 16) as i16) as f32 / self.scale;
        let hit = art::bar_hit(x, y, !self.tip.is_empty(), self.link, self.range());
        let opening = matches!(self.phase, Phase::Opening(_));
        match msg {
            WM_CLOSE | WM_RBUTTONUP => self.close(),
            TICK => return self.beat(),
            // 切换到别的窗口时暂停，画面留在原处，不打断用户的工作。
            WM_ACTIVATE if w == self.screen.0 && (wp & 0xffff) as u32 == WA_INACTIVE => {
                if !self.paused && !opening {
                    self.pause()?;
                }
            }
            WM_MOUSEWHEEL if !opening => {
                // 像转动时间环一样：向上滚回到过去，向下前进。
                let notches = ((wp >> 16) as i16) as i64 / WHEEL_DELTA as i64;
                self.seek(self.position - notches * SECOND)?;
            }
            WM_KEYDOWN if (lp & (1 << 30)) == 0 || matches!(wp as u16, VK_LEFT | VK_RIGHT | VK_OEM_COMMA | VK_OEM_PERIOD) => match wp as u16 {
                VK_ESCAPE => self.close(),
                VK_SPACE => self.pause()?,
                VK_LEFT => self.seek(self.position - SECOND)?,
                VK_RIGHT => self.seek(self.position + SECOND)?,
                VK_OEM_COMMA => self.step(false)?,
                VK_OEM_PERIOD => self.step(true)?,
                VK_UP => self.faster(1, false),
                VK_DOWN => self.faster(-1, false),
                VK_C if GetKeyState(VK_CONTROL as _) < 0 => self.copy()?,
                VK_I if !opening => self.pinch(art::FROM, self.position),
                VK_O if !opening => self.pinch(art::TO, self.position),
                VK_BACK if !opening => {
                    self.trim = (0, self.clip.duration());
                    self.hud();
                }
                VK_F => self.resize()?,
                VK_S if GetKeyState(VK_CONTROL as _) < 0 => self.save(),
                _ => {}
            },
            WM_LBUTTONDOWN if w == self.hud.0 => match hit {
                art::SHUT => self.close(),
                art::SAVE => self.save(),
                art::SHOW => open_folder(),
                _ if opening => self.begin()?,
                art::PLAY => self.pause()?,
                art::SPEED => self.faster(1, true),
                art::COPY => self.copy()?,
                art::FROM | art::TO => {
                    self.pinching = hit;
                    SetCapture(w);
                }
                art::SCRUB => {
                    self.scrubbing = true;
                    SetCapture(w);
                    self.over = Some(x);
                    self.seek(self.snap(x))?;
                }
                _ => {}
            },
            WM_LBUTTONDOWN => {
                let p = cursor();
                self.press = Some((p, POINT { x: p.x - self.rect.left, y: p.y - self.rect.top }));
                self.moved = false;
                SetCapture(w);
            }
            WM_LBUTTONUP if self.scrubbing => {
                let moved = self.moved;
                self.scrubbing = false;
                ReleaseCapture();
                // 没有拖动时保留按下时吸附到的位置。
                if moved {
                    self.scrub(x)?;
                }
                self.moved = false;
                self.sync();
                self.sing();
            }
            WM_LBUTTONUP if self.pinching != 0 => {
                self.pinching = 0;
                ReleaseCapture();
            }
            WM_LBUTTONUP if self.press.is_some() => {
                // 没有拖动就是单击：开场时跳过，播放时暂停或继续。
                let click = !self.moved;
                self.press = None;
                self.moved = false;
                ReleaseCapture();
                if click {
                    self.pause()?;
                }
            }
            WM_CAPTURECHANGED => {
                if self.scrubbing {
                    self.scrubbing = false;
                    self.sync();
                }
                self.press = None;
                self.pinching = 0;
                self.moved = false;
            }
            WM_MOUSEMOVE if self.press.is_some() => {
                let (from, o) = self.press.unwrap();
                let p = cursor();
                self.moved |= (p.x - from.x).abs() + (p.y - from.y).abs() > 6;
                if self.moved {
                    let (w, h) = (self.rect.right - self.rect.left, self.rect.bottom - self.rect.top);
                    let left = (p.x - o.x).clamp(self.work.left - w / 2, self.work.right - w / 2);
                    let top = (p.y - o.y).clamp(self.work.top, self.work.bottom - h / 2);
                    self.rect = RECT { left, top, right: left + w, bottom: top + h };
                    self.place();
                }
            }
            WM_MOUSEMOVE if w == self.hud.0 => {
                if self.scrubbing {
                    // 手指轻微抖动不算拖动，否则吸附的位置会丢失。
                    if self.moved || self.over.is_none_or(|from| (from - x).abs() > 2.) {
                        self.moved = true;
                        self.scrub(x)?;
                    }
                } else if self.pinching != 0 {
                    // 拖动裁剪点时，画面跟着显示那一刻。
                    let at = self.moment(x);
                    self.paused = true;
                    self.over = Some(x);
                    self.pinch(self.pinching, at);
                    self.jump(if self.pinching == art::FROM { self.trim.0 } else { self.trim.1 })?;
                } else {
                    let on = matches!(hit, art::SCRUB | art::FROM | art::TO) && !opening;
                    self.over = on.then_some(x);
                    if self.hot != hit {
                        track(w);
                        self.hot = hit;
                        self.hud();
                    }
                }
            }
            WM_MOUSELEAVE if self.hot != 0 || self.over.is_some() => {
                self.hot = 0;
                self.over = None;
                self.hud();
            }
            _ => {}
        }
        Ok(false)
    }
}
// 点在变化标记附近时，返回那一刻，画面正好落在变化发生的位置。
fn nearest(marks: &[i64], total: i64, x: f32) -> Option<i64> {
    let gap = |t: i64| (art::track_x(t as f32 / total.max(1) as f32) - x).abs();
    marks.iter().copied().min_by(|&a, &b| gap(a).total_cmp(&gap(b))).filter(|&t| gap(t) < 5.)
}
fn save_warning(result: std::thread::Result<std::io::Result<bool>>) -> Option<&'static str> {
    match result {
        Ok(Ok(true)) => None,
        Ok(Ok(false)) => Some("视频已保存，但声音编码失败，只有画面。"),
        _ => Some("视频保存失败，请检查磁盘空间和保存位置。"),
    }
}
impl Drop for Review {
    fn drop(&mut self) {
        unsafe {
            // 先停下通知和后台解码，再收起窗口。
            self.ticker = None;
            self.thumbs = None;
            self.peek = None;
            self.hud.hide();
            self.canvas.hide();
            self.screen.hide();
        }
        if let Some(task) = self.saving.take() {
            if let Some(text) = save_warning(task.join()) {
                message(text);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{gpu::Device, stage::Picture};

    #[test]
    fn clicking_near_a_mark_lands_on_it() {
        let marks = [2 * SECOND, 21 * SECOND / 10, 8 * SECOND];
        let x = |t: i64| art::track_x(t as f32 / (10 * SECOND) as f32);
        for shift in [-4., 0., 4.] {
            assert_eq!(nearest(&marks, 10 * SECOND, x(marks[2]) + shift), Some(marks[2]));
        }
        assert_eq!(nearest(&marks, 10 * SECOND, x(marks[1]) + 1.), Some(marks[1]));
        assert_eq!(nearest(&marks, 10 * SECOND, x(marks[2]) + 6.), None);
        assert_eq!(nearest(&[], 10 * SECOND, 200.), None);
    }
    #[test]
    fn closing_during_save_reports_lost_audio() {
        assert!(save_warning(Ok(Ok(true))).is_none());
        assert!(save_warning(Ok(Ok(false))).unwrap_or_default().contains("声音"));
        assert!(save_warning(Ok(Err(std::io::ErrorKind::WriteZero.into()))).is_some());
    }
    #[test]
    fn rewind_is_unhurried_and_lands_on_the_start() {
        assert_eq!(rewound(REWIND).0, 0.);
        assert_eq!(rewound(REWOUND).0, 1.);
        let mut last = 0.;
        for i in 0..=100 {
            let (p, v) = rewound(REWIND + (REWOUND - REWIND) * i as f32 / 100.);
            assert!(p >= last && v >= 0.);
            last = p;
        }
        assert!(opening(OPENED, 800.).spell < 0.01);
        assert!(closing(CLOSED, 800.).radius < 0.5);
        // 火圈成形前不缩小，之后一路收拢。
        assert_eq!(closing(CLOSED - SPREAD, 800.).radius, 800. * 0.47);
        let mut r = f32::MAX;
        for i in 0..=30 {
            let next = closing(CLOSED * i as f32 / 30., 800.).radius;
            assert!(next <= r);
            r = next;
        }
    }

    // 渲染开场与收场的关键画面：TIMEGEM_FRAME 为一张 1280x720 的 BGRA 原始图。
    #[test]
    #[ignore]
    fn portal() {
        let dir = std::env::var("TIMEGEM_PREVIEW").unwrap();
        let raw = std::fs::read(std::env::var("TIMEGEM_FRAME").unwrap()).unwrap();
        unsafe {
            let _media = Media::init().unwrap();
            let _ = register(Some(DefWindowProcW));
            let g = Device::new().unwrap();
            let host = Window::new(REVIEW, WS_EX_NOREDIRECTIONBITMAP, WS_POPUP, null_mut(), RECT::default()).unwrap();
            let pic = Picture::new(&g.d3d, 1280, 720).unwrap();
            g.ctx.UpdateSubresource(&pic.tex, 0, None, raw.as_ptr().cast(), 1280 * 4, 0);
            let m = MARGIN;
            let (w, h) = (1280. + 2. * m, 720. + 2. * m);
            let mut stage = Stage::new(host.0 as isize, &g.d3d, w as u32, h as u32).unwrap();
            let shots = [0.35, 0.8, 1.2, 1.75, 2.9, 3.7, 4.6, 5.9, 6.3].map(|t| (t, true));
            for (t, open) in shots.into_iter().chain([(0.3, false), (0.6, false), (1., false), (1.3, false)]) {
                let mut s = if open { opening(t, 720.) } else { closing(t, 720.) };
                (s.size, s.scale, s.video) = ([w, h], 1., [m, m, 1280., 720.]);
                stage.draw(&s, &pic, None).unwrap();
                stage.grab(&format!("{dir}/portal_{}{t:.2}.bmp", if open { "open" } else { "shut" }));
            }
            let begin = now();
            for _ in 0..60 {
                stage.draw(&Scene { size: [w, h], scale: 1., video: [m, m, 1280., 720.], ..opening(3., 720.) }, &pic, None).unwrap();
            }
            stage.grab(&format!("{dir}/portal_time.bmp"));
            println!("每帧 {:.2} 毫秒", seconds(now() - begin) * 1000. / 60.);
        }
    }
}

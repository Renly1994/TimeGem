use crate::{
    audio::{Listener, Tape},
    codec::{switchable, Apartment, Encoder, Media, Signal},
    desktop::Desktop,
    video::{compatible, now, Buffer, Clip, Meter, Profile, SECOND},
};
use std::{
    sync::{
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use windows::{
    core::{Error, Result},
    Win32::{
        Foundation::{E_ABORT, E_OUTOFMEMORY},
        Graphics::Direct3D11::ID3D11Device,
    },
};

#[derive(Default)]
struct State {
    buffer: Option<Buffer>,
    device: Option<ID3D11Device>,
    failure: Option<String>,
    // 应录而没来得及录的帧数，以及当前实际采用的帧率。
    lost: u64,
    rate: u32,
}
// 性能面板用到的数字。
#[derive(Clone, Copy, Default)]
pub struct Load {
    pub frames: u64,
    pub lost: u64,
    pub rate: u32,
}
pub struct Recorder {
    state: Arc<Mutex<State>>,
    tx: Sender<Signal>,
    thread: Option<JoinHandle<()>>,
    tape: Arc<Mutex<Tape>>,
    listener: Option<Listener>,
}
impl Recorder {
    pub fn start(monitor: isize, profile: Profile) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::channel();
        let state = Arc::new(Mutex::new(State::default()));
        let shared = state.clone();
        let events = tx.clone();
        let thread = thread::Builder::new().name("timegem-capture".into()).spawn(move || {
            let result = unsafe { run(monitor, profile, &shared, &events, rx) };
            if let Err(e) = result {
                let mut state = shared.lock().unwrap();
                state.failure = Some(format!("回录已停止。{}（{:08X}）", e.message(), e.code().0));
            }
        })?;
        let tape = Arc::new(Mutex::new(Tape::new(profile.seconds)));
        Ok(Self { state, tx, thread: Some(thread), listener: None, tape })
    }
    // 开关声音不影响正在录的画面。关闭时立即释放已录下的声音。
    pub fn set_sound(&mut self, on: bool) {
        if on && self.listener.is_none() {
            self.listener = Some(Listener::start(self.tape.clone()));
        } else if !on {
            self.listener = None;
            self.tape.lock().unwrap().clear();
        }
    }
    pub fn meter(&self) -> Meter {
        self.tape.lock().unwrap().expire(now());
        self.state.lock().unwrap().buffer.as_mut().map(|r| r.meter(now())).unwrap_or_default()
    }
    pub fn snapshot(&self, at: i64) -> Clip {
        let mut clip =
            self.state.lock().unwrap().buffer.as_mut().map(|r| r.snapshot(at)).unwrap_or_default();
        clip.sound = self.tape.lock().unwrap().snapshot(clip.start, clip.end);
        clip
    }
    pub fn load(&self) -> Load {
        let mut state = self.state.lock().unwrap();
        let m = state.buffer.as_mut().map(|r| r.meter(now())).unwrap_or_default();
        Load { frames: m.frames, lost: state.lost, rate: state.rate }
    }
    pub fn device(&self) -> Option<ID3D11Device> {
        self.state.lock().unwrap().device.clone()
    }
    pub fn error(&self) -> Option<String> {
        self.state.lock().unwrap().failure.clone()
    }
}
impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.tx.send(Signal::Stop);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

// 定期检查录制是否吃力，决定是否降低帧率或限制码率。
struct Watch {
    began: i64,
    bytes: usize,
    lost: u64,
    strikes: u32,
    heavy: u32,
    // 过了这个时刻，再试着恢复原来的帧率与编码方式。
    relax: i64,
    reopened: (i64, u32),
}
#[derive(Debug, PartialEq)]
enum Advice {
    Keep,
    Cap(bool),
    Rate(u32),
}
impl Watch {
    const PERIOD: i64 = 5 * SECOND;
    const REST: i64 = 600 * SECOND;
    fn new(t: i64) -> Self {
        Self { began: t, bytes: 0, lost: 0, strikes: 0, heavy: 0, relax: 0, reopened: (0, 0) }
    }
    fn check(&mut self, t: i64, rate: u32, p: Profile, capped: bool) -> Advice {
        let span = t - self.began;
        if span < Self::PERIOD {
            return Advice::Keep;
        }
        let bits = self.bytes as f64 * 8. * SECOND as f64 / span as f64;
        let share = self.lost as f64 * SECOND as f64 / span as f64 / rate as f64;
        (self.began, self.bytes, self.lost) = (t, 0, 0);
        // 连续两轮都吃力才算数，偶尔卡一下不降。
        self.strikes = if share > 0.2 { self.strikes + 1 } else { 0 };
        self.heavy = if !capped && bits > p.bitrate() as f64 * 1.3 { self.heavy + 1 } else { 0 };
        if self.strikes >= 2 {
            self.strikes = 0;
            let lower = match rate {
                31.. => 30,
                21..=30 => 20,
                _ => return Advice::Keep,
            };
            self.relax = t + Self::REST;
            return Advice::Rate(lower);
        }
        if self.heavy >= 2 {
            self.heavy = 0;
            self.relax = t + Self::REST;
            return Advice::Cap(true);
        }
        if self.relax != 0 && t > self.relax {
            if rate < p.fps() {
                return Advice::Rate(p.fps());
            }
            self.relax = 0;
            if capped {
                return Advice::Cap(false);
            }
        }
        Advice::Keep
    }
    // 编码器出错时可以就地重开，一分钟内最多三次。
    fn may_reopen(&mut self, t: i64) -> bool {
        if t - self.reopened.0 > 60 * SECOND {
            self.reopened = (t, 0);
        }
        self.reopened.1 += 1;
        self.reopened.1 <= 3
    }
}

unsafe fn run(
    id: isize,
    profile: Profile,
    shared: &Mutex<State>,
    tx: &Sender<Signal>,
    rx: Receiver<Signal>,
) -> Result<()> {
    let _com = Apartment::init()?;
    let _media = Media::init()?;
    let (g, mut desktop) = Desktop::open(id)?;
    let mut input = desktop.size;
    let out = profile.size(input.0, input.1);
    let mut proc = g.processor(input, out, profile.fps(), true)?;
    let flexible = switchable(&g, out, profile);
    let mut enc = Encoder::open(&g, out, profile, tx, 0, !flexible)?;
    let mut rate = profile.fps();
    let mut interval = SECOND / rate as i64;
    {
        let mut state = shared.lock().unwrap();
        state.device = Some(g.d3d.clone());
        state.buffer = Some(Buffer::new(profile, out.0, out.1));
        state.rate = rate;
    }
    let mut slots = Vec::new();
    let mut next = 0usize;
    let mut inputs = 0usize;
    let mut queued = 0usize;
    let mut reopen = None;
    let mut fresh = true;
    let mut stalled = 0;
    let (mut due, mut last, mut key) = (0, -SECOND, -SECOND);
    let base = now();
    let mut watch = Watch::new(base);
    let mut blocked = None;
    let mut header: Vec<u8> = Vec::new();
    loop {
        let signal = if inputs == 0 || queued >= 3 {
            match rx.recv_timeout(Duration::from_millis(500)) {
                Ok(value) => Some(value),
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
                Err(RecvTimeoutError::Timeout) => None,
            }
        } else {
            // Windows 的通道超时会按系统时钟取整，60 帧时容易多等一整个刷新周期。
            let left = due - now();
            if left > 0 {
                thread::sleep(Duration::from_nanos(left as u64 * 100));
            }
            None
        };
        for event in signal.into_iter().chain(rx.try_iter()) {
            match event {
                Signal::Stop => return Ok(()),
                Signal::Fault(id, code) if id == enc.id => {
                    if !watch.may_reopen(now()) {
                        return Err(Error::from_hresult(code));
                    }
                    reopen = Some(enc.capped);
                }
                Signal::Need(id) if id == enc.id => inputs += 1,
                Signal::Output(id) if id == enc.id => {
                    if let Some(frame) = enc.read()? {
                        queued = queued.saturating_sub(1);
                        watch.bytes += frame.data.len();
                        if frame.key && fresh {
                            // 换过编码器后的第一个关键帧：参数与之前不同就不能放进同一段。
                            if !header.is_empty() && !compatible(&header, &frame.data) {
                                return Err(Error::new(E_ABORT, "编码器参数已变化"));
                            }
                            header = frame.data[..frame.data.len().min(256)].to_vec();
                            fresh = false;
                        }
                        let mut guard = shared.lock().unwrap();
                        if !guard.buffer.as_mut().unwrap().push(base + frame.time, frame.key, frame.data) {
                            return Err(Error::new(E_OUTOFMEMORY, "回录缓存已达到安全上限"));
                        }
                    }
                }
                // 已经换掉的编码器迟到的通知。
                Signal::Need(_) | Signal::Output(_) | Signal::Fault(..) => {}
            }
        }
        let t = now();
        match watch.check(t, rate, profile, enc.capped) {
            Advice::Keep => {}
            // 画面持续很复杂，改用固定码率，以免缓存装不下选定的时长。
            Advice::Cap(on) if flexible => reopen = Some(on),
            Advice::Cap(_) => {}
            Advice::Rate(value) => {
                rate = value;
                interval = SECOND / rate as i64;
                shared.lock().unwrap().rate = rate;
            }
        }
        if let Some(capped) = reopen.take() {
            enc = Encoder::open(&g, out, profile, tx, enc.id.wrapping_add(1), capped)?;
            (inputs, queued, key, fresh) = (0, 0, -SECOND, true);
            slots.clear();
            next = 0;
            stalled = t;
            continue;
        }
        if inputs == 0 || queued >= 3 {
            if t >= due {
                blocked.get_or_insert(t);
            }
            if t - (base + last).max(stalled) > 4 * SECOND {
                if !watch.may_reopen(t) {
                    return Err(Error::new(E_ABORT, "编码器无响应，请切换省电档"));
                }
                reopen = Some(enc.capped);
            }
            continue;
        }
        if let Some(since) = blocked.take() {
            let lost = ((now() - since) / interval) as u64;
            watch.lost += lost;
            shared.lock().unwrap().lost += lost;
        }
        if t < due {
            continue;
        }
        let Some(time) = desktop.next(&g)? else { continue };
        if desktop.size != input {
            // 游戏切换分辨率、旋转屏幕时，按原录像尺寸居中，之前的内容照常保留。
            input = desktop.size;
            proc = g.processor(input, out, profile.fps(), true)?;
            slots.clear();
            next = 0;
        }
        let wall = now();
        let t = (time - base).clamp(0, wall - base);
        let t = if t > last { t } else { wall - base };
        // 留半帧余量吸收桌面合成与鼠标同步的抖动，长时间静止后不追补旧帧。
        due = (due + interval).max(wall + interval / 2);
        if next == slots.len() {
            slots.push(g.surface(&proc, out.0, out.1)?);
        }
        let dst = &slots[next];
        g.convert(&proc, &desktop.tex, 0, &dst.view)?;
        g.ctx.Flush();
        let sample = dst.sample(t, interval)?;
        let force = t - key >= SECOND - interval / 2;
        enc.submit(&sample, force)?;
        if force {
            key = t;
        }
        next = (next + 1) % 3;
        inputs -= 1;
        queued += 1;
        last = t;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::SMOOTH;
    // 需要已解锁的桌面与硬件编码器。只在内存里回看，测试结束后释放。
    #[test]
    #[ignore]
    fn desktop_replay() {
        use windows_sys::Win32::{
            Foundation::{POINT, RECT}, Graphics::{Dwm::DwmFlush, Gdi::*}, UI::WindowsAndMessaging::*,
        };
        use crate::win::{register, Window, REVIEW};
        let _com = Apartment::init().unwrap();
        let _media = Media::init().unwrap();
        let id = unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) } as isize;
        assert!(crate::resident::unlocked());
        // 用不抢焦点的色块驱动桌面刷新，静止桌面本来就只产生一帧。
        let rect = RECT { left: 0, top: 0, right: 32, bottom: 32 };
        let patch = unsafe {
            let _ = register(Some(DefWindowProcW));
            let style = WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST;
            let w = Window::new(REVIEW, style, WS_POPUP, std::ptr::null_mut(), rect).unwrap();
            w.show();
            w
        };
        for quality in [crate::video::ECO, crate::video::STANDARD, SMOOTH, crate::video::SHARP] {
            let rec = Recorder::start(id, Profile { quality, seconds: 60 }).unwrap();
            let begin = now();
            while rec.meter().available < 2 * SECOND {
                assert_eq!(rec.error(), None);
                assert!(now() - begin < 10 * SECOND);
                unsafe {
                    let dc = GetDC(patch.0);
                    let c = ((now() - begin) * 160 / SECOND) as u32 % 160 + 40;
                    SetDCBrushColor(dc, c * 0x10101);
                    FillRect(dc, &rect, GetStockObject(DC_BRUSH));
                    ReleaseDC(patch.0, dc);
                    DwmFlush();
                }
            }
            let clip = rec.snapshot(now());
            assert!(clip.frames.len() > 1 && clip.frames[0].key);
            assert!(clip.frames.windows(2).all(|p| p[0].time < p[1].time));
            let mut file = std::io::Cursor::new(Vec::new());
            crate::mp4::mux(&mut file, &clip, None).unwrap();
            let mut player = unsafe { crate::play::Player::new(&clip, rec.device().unwrap(), 0).unwrap() };
            player.finish_rewind();
            player.render(&clip, clip.duration() / 2).unwrap();
            let shot = player.shot().unwrap();
            assert_eq!((shot.width, shot.height), (clip.width, clip.height));
            println!("{}×{}，{} 帧档，收到 {} 帧，丢失 {} 帧", clip.width, clip.height, clip.fps, clip.frames.len(), rec.load().lost);
            let stop = now();
            drop(rec);
            assert!(now() - stop < SECOND);
        }
    }
    #[test]
    fn load_is_reduced_only_when_it_persists() {
        let p = Profile { quality: SMOOTH, seconds: 60 };
        let mut w = Watch::new(0);
        let mut at = 0;
        let mut round = |w: &mut Watch, lost, bytes, rate, capped| {
            at += Watch::PERIOD;
            (w.lost, w.bytes) = (lost, bytes);
            w.check(at, rate, p, capped)
        };
        assert_eq!(round(&mut w, 100, 0, 60, false), Advice::Keep);
        assert_eq!(round(&mut w, 0, 0, 60, false), Advice::Keep);
        assert_eq!(round(&mut w, 100, 0, 60, false), Advice::Keep);
        assert_eq!(round(&mut w, 100, 0, 60, false), Advice::Rate(30));
        let busy = 8_000_000;
        assert_eq!(round(&mut w, 0, busy, 30, false), Advice::Keep);
        assert_eq!(round(&mut w, 0, busy, 30, false), Advice::Cap(true));
        for _ in 0..119 {
            assert_eq!(round(&mut w, 0, busy, 30, true), Advice::Keep);
        }
        assert_eq!(round(&mut w, 0, 0, 30, true), Advice::Keep);
        assert_eq!(round(&mut w, 0, 0, 30, true), Advice::Rate(60));
        assert_eq!(round(&mut w, 0, 0, 60, true), Advice::Cap(false));
    }
    #[test]
    fn a_broken_encoder_is_not_reopened_forever() {
        let mut w = Watch::new(0);
        assert!((0..3).all(|i| w.may_reopen(100 * SECOND + i)));
        assert!(!w.may_reopen(101 * SECOND));
        assert!(w.may_reopen(200 * SECOND));
    }
}

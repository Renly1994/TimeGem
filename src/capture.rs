use crate::{
    audio::{Listener, Tape},
    codec::{switchable, Apartment, Encoder, Media, Signal},
    gpu::Device,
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
    core::{factory, Error, Interface, Result},
    Foundation::{TimeSpan, TypedEventHandler},
    Graphics::{Capture::*, DirectX::DirectXPixelFormat},
    Security::Authorization::AppCapabilityAccess::AppCapabilityAccessStatus,
    Win32::{
        Foundation::{E_ABORT, E_FAIL, E_OUTOFMEMORY},
        Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D},
        Graphics::Gdi::HMONITOR,
        System::WinRT::{
            Direct3D11::IDirect3DDxgiInterfaceAccess, Graphics::Capture::IGraphicsCaptureItemInterop,
        },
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

unsafe fn source(id: isize) -> Result<GraphicsCaptureItem> {
    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    interop.CreateForMonitor(HMONITOR(id as _))
}

fn request_borderless(session: &GraphicsCaptureSession) {
    let Ok(request) = GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Borderless) else {
        return;
    };
    let session = session.clone();
    let (done, wait) = mpsc::channel();
    let result = request.when(move |access| {
        if matches!(access, Ok(AppCapabilityAccessStatus::Allowed)) {
            let _ = session.SetIsBorderRequired(false);
        }
        let _ = done.send(());
    });
    // 已授权时在首帧前去掉边框。若系统等待确认，继续回录，获准后再关闭边框。
    if result.is_ok() {
        let _ = wait.recv_timeout(Duration::from_millis(250));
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
    if !GraphicsCaptureSession::IsSupported()? {
        return Err(Error::new(E_FAIL, "系统不支持屏幕捕获"));
    }
    let item = source(id)?;
    let mut size = item.Size()?;
    if size.Width <= 0 || size.Height <= 0 {
        return Err(Error::new(E_FAIL, "显示器不可用"));
    }
    let input = (size.Width as u32, size.Height as u32);
    let out = profile.size(input.0, input.1);
    let g = Device::new()?;
    let mut proc = g.processor(input, out, profile.fps(), true)?;
    let flexible = switchable(&g, out, profile);
    let mut enc = Encoder::open(&g, out, profile, tx, 0, !flexible)?;
    // 采集保留两个待取画面，转换纹理只在真正用到时分配。
    let device = g.capture_device()?;
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &device,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        2,
        size,
    )?;
    let session = pool.CreateCaptureSession(&item)?;
    request_borderless(&session);
    let mut rate = profile.fps();
    let mut interval = SECOND / rate as i64;
    let _ = session.SetMinUpdateInterval(TimeSpan { Duration: interval * 94 / 100 });
    let notice = tx.clone();
    let frame_token = pool.FrameArrived(&TypedEventHandler::new(move |_, _| {
        let _ = notice.send(Signal::Frame);
        Ok(())
    }))?;
    let notice = tx.clone();
    let closed_token = item.Closed(&TypedEventHandler::new(move |_, _| {
        let _ = notice.send(Signal::Closed);
        Ok(())
    }))?;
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
    let mut pending = false;
    let mut reopen = None;
    let mut fresh = true;
    let mut stalled = 0;
    let (mut due, mut last, mut key) = (0, -SECOND, -SECOND);
    let base = now();
    let mut watch = Watch::new(base);
    let mut blocked = None;
    let mut header: Vec<u8> = Vec::new();
    session.StartCapture()?;
    let result = (|| -> Result<()> {
        loop {
            let signal = if pending {
                let timeout = if inputs == 0 || queued >= 3 {
                    Duration::from_millis(1500)
                } else {
                    Duration::from_nanos((due - now()).max(0) as u64 * 100)
                };
                match rx.recv_timeout(timeout) {
                    Ok(value) => Some(value),
                    Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => None,
                }
            } else {
                rx.recv().ok()
            };
            for event in signal.into_iter().chain(rx.try_iter()) {
                match event {
                    Signal::Closed => return Err(Error::new(E_ABORT, "显示器已断开")),
                    Signal::Stop => return Ok(()),
                    Signal::Fault(id, code) if id == enc.id => {
                        if !watch.may_reopen(now()) {
                            return Err(Error::from_hresult(code));
                        }
                        reopen = Some(enc.capped);
                    }
                    Signal::Frame => pending = true,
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
                    let _ = session.SetMinUpdateInterval(TimeSpan { Duration: interval * 94 / 100 });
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
            if !pending {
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
            if now() < due {
                continue;
            }
            pending = false;
            let mut frame = match pool.TryGetNextFrame() {
                Ok(f) => f,
                Err(e) if e.code().is_ok() => continue,
                Err(e) => return Err(e),
            };
            if let Ok(newer) = pool.TryGetNextFrame() {
                frame = newer;
            }
            let current = frame.ContentSize()?;
            if current.Width != size.Width || current.Height != size.Height {
                // 游戏切换分辨率、旋转屏幕：录像尺寸不变，新画面按比例居中，之前的内容照常保留。
                frame.Close()?;
                if current.Width <= 0 || current.Height <= 0 {
                    return Err(Error::new(E_ABORT, "显示器不可用"));
                }
                size = current;
                proc = g.processor((size.Width as u32, size.Height as u32), out, profile.fps(), true)?;
                slots.clear();
                next = 0;
                pool.Recreate(&device, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, size)?;
                continue;
            }
            if let Some(since) = blocked.take() {
                let lost = ((now() - since) / interval) as u64;
                watch.lost += lost;
                shared.lock().unwrap().lost += lost;
            }
            let wall = now();
            let mut t = (frame.SystemRelativeTime()?.Duration - base).clamp(0, wall - base);
            if t <= last {
                t = wall - base;
            }
            due = (due + interval).max(wall + interval * 4 / 5);
            let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
            let tex: ID3D11Texture2D = access.GetInterface()?;
            if next == slots.len() {
                slots.push(g.surface(&proc, out.0, out.1)?);
            }
            let dst = &slots[next];
            g.convert(&proc, &tex, 0, &dst.view)?;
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
            frame.Close()?;
        }
        Ok(())
    })();
    let _ = pool.RemoveFrameArrived(frame_token);
    let _ = item.RemoveClosed(closed_token);
    let _ = session.Close();
    let _ = pool.Close();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::SMOOTH;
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

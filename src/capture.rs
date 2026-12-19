use crate::{
    audio::{Listener, Tape},
    codec::{Apartment, Encoder, Media, Signal},
    gpu::Device,
    video::{now, Buffer, Clip, Meter, Profile, SECOND},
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
    let size = item.Size()?;
    if size.Width <= 0 || size.Height <= 0 {
        return Err(Error::new(E_FAIL, "显示器不可用"));
    }
    let input = (size.Width as u32, size.Height as u32);
    let out = profile.size(input.0, input.1);
    let g = Device::new()?;
    let proc = g.processor(input, out, profile.fps(), true)?;
    let mut enc = Encoder::open(&g, out, profile, tx)?;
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
    let interval = SECOND / profile.fps() as i64;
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
    }
    let mut slots = Vec::new();
    let mut next = 0usize;
    let mut inputs = 0usize;
    let mut queued = 0usize;
    let mut pending = false;
    let (mut due, mut last, mut key) = (0, -SECOND, -SECOND);
    let base = now();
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
                    Signal::Fault(code) => return Err(Error::from_hresult(code)),
                    Signal::Frame => pending = true,
                    Signal::Need => inputs += 1,
                    Signal::Output => {
                        if let Some(frame) = enc.read()? {
                            queued = queued.saturating_sub(1);
                            let mut guard = shared.lock().unwrap();
                            if !guard.buffer.as_mut().unwrap().push(base + frame.time, frame.key, frame.data) {
                                return Err(Error::new(E_OUTOFMEMORY, "回录缓存已达到安全上限"));
                            }
                        }
                    }
                }
            }
            if !pending {
                continue;
            }
            if inputs == 0 || queued >= 3 {
                if now() - base - last > 4 * SECOND {
                    return Err(Error::new(E_ABORT, "编码器无响应，请切换省电档"));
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
                return Err(Error::new(E_ABORT, "屏幕尺寸已变化，请重新开启回录"));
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

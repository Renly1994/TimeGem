// 系统声音：录制、倒放与写入视频。全部使用 48 kHz 双声道 16 位，时间轴与画面共用同一个时钟。
use crate::{
    codec::{transform_into, Apartment, Media},
    gpu::require,
    video::{now, Clip, SECOND},
};
use std::{
    collections::VecDeque,
    mem::{size_of, ManuallyDrop},
    slice,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use windows::{
    core::{implement, Error, Interface, Ref, Result, HRESULT},
    Win32::{
        Foundation::E_FAIL,
        Media::{Audio::*, MediaFoundation::*},
        System::{
            Com::{StructuredStorage::PROPVARIANT, *},
            Variant::VT_BLOB,
        },
    },
};

pub const RATE: i64 = 48_000;
// 每 0.1 秒存成一块，整块无声就不占内存。
const SLOT: i64 = RATE / 10;
const BLOCK: usize = SLOT as usize * 2;

// 100 纳秒时刻与采样序号的换算。
fn sample_at(t: i64) -> i64 {
    t * 3 / 625
}

// 一段声音，按块号从小到大排列，缺少的块即静音。
#[derive(Clone, Default)]
pub struct Track(Vec<(i64, Arc<[i16]>)>);
impl Track {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn trim(&mut self, start: i64) {
        let first = sample_at(start).div_euclid(SLOT);
        self.0.retain(|b| b.0 >= first);
    }
}
// 连续读取时记住当前块，避免逐个采样查找。
struct Reader {
    track: Track,
    slot: i64,
    index: Option<usize>,
}
impl Reader {
    fn new(track: Track) -> Self {
        Self { track, slot: i64::MIN, index: None }
    }
    fn at(&mut self, n: i64) -> [f32; 2] {
        let slot = n.div_euclid(SLOT);
        if slot != self.slot {
            self.slot = slot;
            self.index = self.track.0.binary_search_by_key(&slot, |b| b.0).ok();
        }
        let Some(i) = self.index else { return [0.; 2] };
        let k = n.rem_euclid(SLOT) as usize * 2;
        let data = &self.track.0[i].1;
        [data[k] as f32, data[k + 1] as f32]
    }
}

// 录制中的环形缓存。
pub struct Tape {
    slots: VecDeque<(i64, Arc<[i16]>)>,
    open: Vec<i16>,
    slot: i64,
    cursor: i64,
    keep: i64,
}
impl Tape {
    pub fn new(seconds: u32) -> Self {
        Self {
            slots: VecDeque::new(),
            open: vec![0; BLOCK],
            slot: i64::MIN,
            cursor: i64::MIN / 2,
            keep: (seconds as i64 + 2) * RATE,
        }
    }
    // at 为首个采样的时刻。相邻数据包的时间戳会有细微抖动，误差不大时直接首尾相接，避免爆音。
    pub fn write(&mut self, at: i64, pcm: &[i16]) {
        let mut at = sample_at(at);
        if (at - self.cursor).abs() < RATE / 50 {
            at = self.cursor;
        } else if self.slot != i64::MIN {
            at = at.max(self.slot * SLOT);
        }
        let mut rest = pcm;
        while !rest.is_empty() {
            let slot = at.div_euclid(SLOT);
            if slot != self.slot {
                self.close();
                self.slot = slot;
            }
            let from = at.rem_euclid(SLOT) as usize * 2;
            let n = rest.len().min(BLOCK - from);
            self.open[from..from + n].copy_from_slice(&rest[..n]);
            rest = &rest[n..];
            at += n as i64 / 2;
        }
        self.cursor = at;
    }
    fn pending(&self) -> Option<(i64, Arc<[i16]>)> {
        // 系统混音会留下 ±1 的抖动底噪，同样视为无声。
        self.open.iter().any(|v| v.unsigned_abs() > 2).then(|| (self.slot, Arc::from(self.open.as_slice())))
    }
    fn close(&mut self) {
        if let Some(block) = self.pending() {
            self.slots.push_back(block);
        }
        self.open.fill(0);
    }
    pub fn clear(&mut self) {
        self.slots = VecDeque::new();
        self.open.fill(0);
    }
    pub fn expire(&mut self, t: i64) {
        let cutoff = sample_at(t) - self.keep;
        // 静音后可能再也没有新包来封存最后一块。
        if self.slot != i64::MIN && (self.slot + 1) * SLOT < cutoff {
            self.open.fill(0);
            self.slot = i64::MIN;
        }
        while self.slots.front().is_some_and(|b| (b.0 + 1) * SLOT < cutoff) {
            self.slots.pop_front();
        }
    }
    pub fn snapshot(&mut self, start: i64, end: i64) -> Track {
        self.expire(end);
        let last = sample_at(end).div_euclid(SLOT);
        let mut track = Track(self.slots.iter().cloned().chain(self.pending()).filter(|b| b.0 <= last).collect());
        track.trim(start);
        track
    }
}

fn format() -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: 2,
        nSamplesPerSec: RATE as u32,
        nAvgBytesPerSec: RATE as u32 * 4,
        nBlockAlign: 4,
        wBitsPerSample: 16,
        cbSize: 0,
    }
}
const CONVERT: u32 = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Ready(mpsc::Sender<()>);
impl IActivateAudioInterfaceCompletionHandler_Impl for Ready_Impl {
    fn ActivateCompleted(&self, _: Ref<IActivateAudioInterfaceAsyncOperation>) -> Result<()> {
        let _ = self.0.send(());
        Ok(())
    }
}

// 录下除本程序以外的所有声音，回看时的倒放声不会被再次录进去。
unsafe fn others() -> Result<IAudioClient> {
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        ..Default::default()
    };
    params.Anonymous.ProcessLoopbackParams = AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
        TargetProcessId: std::process::id(),
        ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
    };
    // 参数在栈上，不能交给 PROPVARIANT 的析构去释放。
    let mut value = ManuallyDrop::new(PROPVARIANT::default());
    let inner = &mut *value.Anonymous.Anonymous;
    inner.vt = VT_BLOB;
    inner.Anonymous.blob =
        BLOB { cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32, pBlobData: (&raw mut params).cast() };
    let (tx, rx) = mpsc::channel();
    let handler: IActivateAudioInterfaceCompletionHandler = Ready(tx).into();
    let task = ActivateAudioInterfaceAsync(
        VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
        &IAudioClient::IID,
        Some(&*value),
        &handler,
    )?;
    // 参数必须保留到激活完成。
    let _ = rx.recv();
    let (mut code, mut client) = (HRESULT(0), None);
    task.GetActivateResult(&mut code, &mut client)?;
    code.ok()?;
    let client: IAudioClient = require(client)?.cast()?;
    client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK | CONVERT, 2_000_000, 0, &format(), None)?;
    Ok(client)
}
unsafe fn speaker() -> Result<(IMMDeviceEnumerator, IMMDevice)> {
    let list: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let device = list.GetDefaultAudioEndpoint(eRender, eConsole)?;
    Ok((list, device))
}
unsafe fn name(device: &IMMDevice) -> Result<String> {
    let id = device.GetId()?;
    let text = id.to_string().unwrap_or_default();
    CoTaskMemFree(Some(id.0 as _));
    Ok(text)
}
// 较旧的系统退回到整个扬声器的回环。
unsafe fn everything(device: &IMMDevice) -> Result<IAudioClient> {
    let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
    client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK | CONVERT, 2_000_000, 0, &format(), None)?;
    Ok(client)
}

unsafe fn record(stop: &AtomicBool, whole: bool, mut take: impl FnMut(i64, &[i16])) -> Result<()> {
    let mut watch = None;
    let client = match if whole { Err(Error::from_hresult(E_FAIL)) } else { others() } {
        Ok(client) => client,
        Err(_) => {
            let (list, device) = speaker()?;
            let client = everything(&device)?;
            watch = Some((list, name(&device)?));
            client
        }
    };
    let capture: IAudioCaptureClient = client.GetService()?;
    client.Start()?;
    let mut checked = now();
    while !stop.load(Ordering::Relaxed) {
        thread::sleep(Duration::from_millis(15));
        while capture.GetNextPacketSize()? != 0 {
            let (mut data, mut frames, mut flags, mut stamp) = (std::ptr::null_mut(), 0, 0, 0);
            capture.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut stamp))?;
            let length = frames as i64 * SECOND / RATE;
            let t = now();
            // 时间戳缺失或明显不合理时，按刚刚收到来估计。
            let valid = flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 == 0
                && (t - SECOND..=t + SECOND / 10).contains(&(stamp as i64));
            let at = if valid { stamp as i64 } else { t - length };
            if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 == 0 && !data.is_null() {
                take(at, slice::from_raw_parts(data.cast(), frames as usize * 2));
            }
            capture.ReleaseBuffer(frames)?;
        }
        // 换了耳机或音箱后，跟随新的默认设备。
        if let Some((list, id)) = &watch {
            if now() - checked > SECOND {
                checked = now();
                if name(&list.GetDefaultAudioEndpoint(eRender, eConsole)?)? != *id {
                    break;
                }
            }
        }
    }
    client.Stop()
}

struct Worker {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}
impl Worker {
    // 声音设备出错只影响声音：稍后重试，不打断画面。
    fn start(name: &str, mut work: impl FnMut(&AtomicBool) -> Result<()> + Send + 'static) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let thread = thread::Builder::new().name(name.into()).spawn(move || {
            let Ok(_com) = Apartment::init() else { return };
            while !flag.load(Ordering::Relaxed) {
                let _ = work(&flag);
                for _ in 0..20 {
                    if flag.load(Ordering::Relaxed) {
                        break;
                    }
                    thread::sleep(Duration::from_millis(25));
                }
            }
        });
        Self { stop, thread: thread.ok() }
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub struct Listener {
    _worker: Worker,
}
impl Listener {
    pub fn start(tape: Arc<Mutex<Tape>>) -> Self {
        let work = move |stop: &AtomicBool| unsafe {
            record(stop, false, |at, pcm| tape.lock().unwrap().write(at, pcm))
        };
        Self { _worker: Worker::start("timegem-listen", work) }
    }
}

// ───────────── 回看时的声音 ─────────────

// 归一化时间 → (进度, 进度的导数)。画面与声音用同一条曲线。
pub type Glide = fn(f64) -> (f64, f64);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Motion {
    Silent,
    // 片段零秒对应的时刻。
    Forward(i64),
    // 倒流开始与结束的时刻。
    Rewind(i64, i64),
}

// 倒放的最高速度。再快就只剩刺耳的尖声，改为跳着往回放。
const FASTEST: f64 = 1.6;
const HOP: i64 = RATE * 9 / 100;

struct Mixer {
    reader: Reader,
    first: i64,
    length: i64,
    glide: Glide,
    // 倒放总采样数与超速区间的起点，随倒流时长缓存。
    span: i64,
    knee: f64,
}
impl Mixer {
    fn new(clip: &Clip, glide: Glide) -> Self {
        Self {
            reader: Reader::new(clip.sound.clone()),
            first: sample_at(clip.start),
            length: sample_at(clip.duration()),
            glide,
            span: 0,
            knee: 0.,
        }
    }
    fn read(&mut self, p: f64) -> [f32; 2] {
        let p = p.clamp(0., (self.length - 1).max(0) as f64);
        let k = (p - p.floor()) as f32;
        let n = self.first + p as i64;
        let (a, b) = (self.reader.at(n), self.reader.at(n + 1));
        [a[0] + (b[0] - a[0]) * k, a[1] + (b[1] - a[1]) * k]
    }
    // 某一时刻每个输出采样要倒退多少个录音采样。
    fn rate(&self, u: f64) -> f64 {
        (self.glide)(u).1 * self.length as f64 / self.span as f64
    }
    fn prepare(&mut self, span: i64) {
        if self.span == span {
            return;
        }
        self.span = span;
        let (mut lo, mut hi) = (0., 0.5);
        if self.rate(0.5) <= FASTEST {
            lo = 0.5;
        } else {
            for _ in 0..40 {
                let mid = (lo + hi) * 0.5;
                if self.rate(mid) > FASTEST {
                    hi = mid
                } else {
                    lo = mid
                }
            }
        }
        self.knee = lo;
    }
    // 限速之后累计倒退的距离。曲线左右对称，只有中段超速。
    fn limited(&self, u: f64) -> f64 {
        let (n, k) = (self.length as f64, self.knee);
        let p = |u: f64| (self.glide)(u).0 * n;
        if u <= k {
            p(u)
        } else if u <= 1. - k {
            p(k) + FASTEST * (u - k) * self.span as f64
        } else {
            p(k) + FASTEST * (1. - 2. * k) * self.span as f64 + p(u) - p(1. - k)
        }
    }
    fn sample(&mut self, motion: Motion, tau: i64) -> [f32; 2] {
        match motion {
            Motion::Silent => [0.; 2],
            Motion::Forward(start) => {
                let n = tau - sample_at(start);
                if (0..self.length).contains(&n) {
                    self.reader.at(self.first + n)
                } else {
                    [0.; 2]
                }
            }
            Motion::Rewind(from, to) => {
                let (a, b) = (sample_at(from), sample_at(to));
                if tau < a || tau >= b || self.length < 2 {
                    return [0.; 2];
                }
                self.prepare(b - a);
                let span = (b - a) as f64;
                let at = |t: i64| ((t - a) as f64 / span).clamp(0., 1.);
                let u = at(tau);
                // 两片相互重叠的声音各自从画面所在的位置往回读。没有超速时两片完全重合，就是连续的倒放。
                let k = (tau - a) / HOP;
                let mut out = [0.; 2];
                for k in [k, k + 1] {
                    let middle = k * HOP;
                    let c = at(a + middle);
                    let back = (self.glide)(c).0 * self.length as f64 + self.limited(u) - self.limited(c);
                    let x = (tau - a - middle) as f64 / HOP as f64;
                    let window = (0.5 + 0.5 * (x * std::f64::consts::PI).cos()) as f32;
                    let v = self.read(self.length as f64 - 1. - back);
                    out[0] += v[0] * window;
                    out[1] += v[1] * window;
                }
                // 几乎停住时只剩低频的推动声，淡掉。
                let gain = (self.rate(u) / 0.3).min(1.) as f32;
                [out[0] * gain, out[1] * gain]
            }
        }
    }
}

pub struct Voice {
    wanted: Arc<Mutex<(Motion, i64)>>,
    _worker: Option<Worker>,
}
impl Voice {
    pub fn new(clip: &Clip, glide: Glide) -> Self {
        let wanted = Arc::new(Mutex::new((Motion::Silent, 1)));
        let shared = wanted.clone();
        // 这一段没有声音时不占用播放设备。
        let worker = (!clip.sound.is_empty()).then(|| {
            let mut mixer = Mixer::new(clip, glide);
            Worker::start("timegem-voice", move |stop| unsafe { speak(stop, &mut mixer, &shared) })
        });
        Self { wanted, _worker: worker }
    }
    // fade 为与上一个状态交叉淡化的毫秒数。
    pub fn set(&self, motion: Motion, fade: i64) {
        let mut wanted = self.wanted.lock().unwrap();
        if wanted.0 != motion {
            *wanted = (motion, (fade * RATE / 1000).max(1));
        }
    }
}

unsafe fn speak(stop: &AtomicBool, mixer: &mut Mixer, wanted: &Mutex<(Motion, i64)>) -> Result<()> {
    let client: IAudioClient = speaker()?.1.Activate(CLSCTX_ALL, None)?;
    client.Initialize(AUDCLNT_SHAREMODE_SHARED, CONVERT, SECOND / 10, 0, &format(), None)?;
    let render: IAudioRenderClient = client.GetService()?;
    let room = client.GetBufferSize()?.min(RATE as u32 * 7 / 100);
    let latency = sample_at(client.GetStreamLatency().unwrap_or(0));
    let (mut current, mut previous) = (Motion::Silent, Motion::Silent);
    let (mut left, mut total) = (0, 1);
    let mut cursor = 0;
    let mut started = false;
    while !stop.load(Ordering::Relaxed) {
        let padding = client.GetCurrentPadding()?;
        let n = room.saturating_sub(padding);
        if n > 0 {
            let (motion, fade) = *wanted.lock().unwrap();
            if motion != current {
                (previous, current, left, total) = (current, motion, fade, fade);
            }
            // 这批采样真正被听到的时刻。偏差较大（如刚开始或卡顿之后）才重新对齐。
            let ideal = sample_at(now()) + padding as i64 + latency;
            if (cursor - ideal).abs() > RATE / 33 {
                cursor = ideal;
            }
            let data = slice::from_raw_parts_mut(render.GetBuffer(n)?.cast::<i16>(), n as usize * 2);
            for out in data.chunks_exact_mut(2) {
                let mut v = mixer.sample(current, cursor);
                if left > 0 {
                    let k = left as f32 / total as f32;
                    let old = mixer.sample(previous, cursor);
                    v = [v[0] * (1. - k) + old[0] * k, v[1] * (1. - k) + old[1] * k];
                    left -= 1;
                }
                out[0] = v[0] as i16;
                out[1] = v[1] as i16;
                cursor += 1;
            }
            render.ReleaseBuffer(n, 0)?;
        }
        if !started {
            client.Start()?;
            started = true;
        }
        thread::sleep(Duration::from_millis(8));
    }
    client.Stop()
}

// ───────────── 保存 ─────────────

pub struct Aac {
    pub config: Vec<u8>,
    pub packets: Vec<Vec<u8>>,
}
// 每个 AAC 包的采样数。系统编码器已去掉起始延迟，首包就是片段的第一个采样。
pub const PACKET: u32 = 1024;

pub fn encode(clip: &Clip) -> Result<Option<Aac>> {
    if clip.sound.is_empty() {
        return Ok(None);
    }
    let _com = Apartment::init()?;
    let _media = Media::init()?;
    unsafe { compress(clip).map(Some) }
}
unsafe fn compress(clip: &Clip) -> Result<Aac> {
    let mft: IMFTransform = CoCreateInstance(&AACMFTEncoder, None, CLSCTX_INPROC_SERVER)?;
    let kind = |sub, bytes: u32| -> Result<IMFMediaType> {
        let ty = MFCreateMediaType()?;
        ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        ty.SetGUID(&MF_MT_SUBTYPE, sub)?;
        ty.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        ty.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE as u32)?;
        ty.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
        ty.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bytes)?;
        Ok(ty)
    };
    let input = kind(&MFAudioFormat_PCM, RATE as u32 * 4)?;
    input.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
    mft.SetInputType(0, &input, 0)?;
    let output = kind(&MFAudioFormat_AAC, 24_000)?;
    mft.SetOutputType(0, &output, 0)?;
    // 用户数据为 HEAACWAVEINFO 的后 12 字节，其后是 AudioSpecificConfig。
    let current = mft.GetOutputCurrentType(0)?;
    let mut blob = vec![0u8; current.GetBlobSize(&MF_MT_USER_DATA)? as usize];
    current.GetBlob(&MF_MT_USER_DATA, &mut blob, None)?;
    if blob.len() < 14 {
        return Err(Error::new(E_FAIL, "音频编码器不可用"));
    }
    let info = mft.GetOutputStreamInfo(0)?;
    mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
    mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
    let samples = sample_at(clip.duration());
    let first = sample_at(clip.start);
    let mut reader = Reader::new(clip.sound.clone());
    let mut packets = Vec::with_capacity((samples / PACKET as i64) as usize + 3);
    let drain = |packets: &mut Vec<Vec<u8>>| -> Result<()> {
        loop {
            match transform_into(&mft, 0, &info, 8192) {
                Ok(sample) => {
                    let buffer = sample.ConvertToContiguousBuffer()?;
                    let (mut data, mut n) = (std::ptr::null_mut(), 0);
                    buffer.Lock(&mut data, None, Some(&mut n))?;
                    packets.push(slice::from_raw_parts(data, n as usize).to_vec());
                    buffer.Unlock()?;
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                Err(e) => return Err(e),
            }
        }
    };
    let mut at = 0;
    while at < samples {
        let n = (samples - at).min(PACKET as i64 * 8);
        let buffer = MFCreateMemoryBuffer(n as u32 * 4)?;
        let mut data = std::ptr::null_mut();
        buffer.Lock(&mut data, None, None)?;
        for (i, out) in slice::from_raw_parts_mut(data.cast::<i16>(), n as usize * 2).chunks_exact_mut(2).enumerate() {
            let v = reader.at(first + at + i as i64);
            out[0] = v[0] as i16;
            out[1] = v[1] as i16;
        }
        buffer.Unlock()?;
        buffer.SetCurrentLength(n as u32 * 4)?;
        let sample = MFCreateSample()?;
        sample.AddBuffer(&buffer)?;
        sample.SetSampleTime(at * SECOND / RATE)?;
        sample.SetSampleDuration(n * SECOND / RATE)?;
        mft.ProcessInput(0, &sample, 0)?;
        drain(&mut packets)?;
        at += n;
    }
    mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)?;
    mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)?;
    drain(&mut packets)?;
    if packets.is_empty() {
        return Err(Error::new(E_FAIL, "音频编码没有输出"));
    }
    Ok(Aac { config: blob[12..].to_vec(), packets })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn linear(u: f64) -> (f64, f64) {
        (u, 1.)
    }
    fn clip(seconds: i64, wave: impl Fn(i64) -> i16) -> Clip {
        let mut tape = Tape::new(60);
        let pcm: Vec<i16> = (0..seconds * RATE).flat_map(|n| [wave(n); 2]).collect();
        for (i, part) in pcm.chunks(960).enumerate() {
            // 时间戳带有抖动，录下来仍应首尾相接。
            let jitter = if i % 3 == 1 { 9_000 } else { 0 };
            tape.write(7 * SECOND + i as i64 * 100_000 + jitter, part);
        }
        let (start, end) = (7 * SECOND, (7 + seconds) * SECOND);
        Clip { start, end, sound: tape.snapshot(start, end), ..Default::default() }
    }
    #[test]
    fn tape_is_continuous_and_silence_is_free() {
        let c = clip(2, |n| (n % 30_000) as i16 + 9);
        let mut r = Reader::new(c.sound);
        let first = sample_at(c.start);
        assert!((0..2 * RATE).all(|n| r.at(first + n)[0] == (n % 30_000 + 9) as f32));
        assert!(clip(2, |_| 0).sound.is_empty());
        let mut tape = Tape::new(60);
        tape.write(0, &[5; 960]);
        tape.write(70 * SECOND, &[6; 960]);
        assert_eq!(tape.snapshot(0, 70 * SECOND).0.len(), 1);
        tape.clear();
        assert!(tape.snapshot(0, 70 * SECOND).is_empty());
    }
    #[test]
    fn silence_expires_unfinished_block() {
        let mut tape = Tape::new(60);
        tape.write(0, &[5; 960]);
        tape.expire(60 * SECOND);
        assert!(tape.pending().is_some());
        tape.expire(70 * SECOND);
        assert!(tape.pending().is_none());
        tape.write(71 * SECOND, &[6; 960]);
        assert_eq!(tape.slots.len(), 0);
        assert!(tape.pending().is_some());
    }
    #[test]
    fn forward_matches_the_recording() {
        let c = clip(1, |n| (n % 20_000) as i16);
        let mut m = Mixer::new(&c, linear);
        let start = 400 * SECOND;
        for n in [0, 1, 4799, 4800, 47_999] {
            assert_eq!(m.sample(Motion::Forward(start), sample_at(start) + n)[0], (n % 20_000) as f32);
        }
        assert_eq!(m.sample(Motion::Forward(start), sample_at(start) + RATE)[0], 0.);
        assert_eq!(m.sample(Motion::Silent, sample_at(start) + 100)[0], 0.);
    }
    #[test]
    fn rewind_reads_backwards() {
        // 与录音等速倒退时，应当逐个采样地倒着读。
        let c = clip(1, |n| (n / 4) as i16);
        let mut m = Mixer::new(&c, linear);
        let motion = Motion::Rewind(100 * SECOND, 101 * SECOND);
        for n in (0..RATE).step_by(617) {
            let v = m.sample(motion, 100 * RATE + n)[0];
            assert!((v - ((RATE - 1 - n) / 4) as f32).abs() < 2., "{n} {v}");
        }
        // 十秒压进一秒：限速，但仍跟着画面的位置往回走。
        let c = clip(10, |n| (n / 20) as i16);
        let mut m = Mixer::new(&c, linear);
        for n in (HOP..RATE - HOP).step_by(997) {
            let v = m.sample(motion, 100 * RATE + n)[0];
            assert!((v - ((10 * RATE - 10 * n) / 20) as f32).abs() < 2000., "{n} {v}");
        }
    }
    // 录下系统正在播放的全部声音：TIMEGEM_LISTEN 为输出的原始 PCM，TIMEGEM_SECONDS 为秒数。
    // TIMEGEM_OTHERS=1 时使用与正式录制相同的方式（排除本进程）。
    #[test]
    #[ignore]
    fn listen() {
        let _com = Apartment::init().unwrap();
        let seconds: i64 = std::env::var("TIMEGEM_SECONDS").unwrap().parse().unwrap();
        let mut out = vec![0i16; (seconds * RATE * 2) as usize];
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_secs(seconds as u64));
            flag.store(true, Ordering::Relaxed);
        });
        let begin = now();
        let mut ages = Vec::new();
        unsafe {
            if std::env::var_os("TIMEGEM_OTHERS").is_some() {
                others().unwrap();
            }
            record(&stop, std::env::var_os("TIMEGEM_OTHERS").is_none(), |at, pcm| {
                ages.push((now() - at) / 10_000);
                let from = (sample_at(at - begin).max(0) * 2) as usize;
                for (o, v) in out.iter_mut().skip(from).zip(pcm) {
                    *o = *v;
                }
            })
            .unwrap();
        }
        println!("begin {begin} packets {} age ms {:?}", ages.len(), &ages[..ages.len().min(12)]);
        let bytes: Vec<u8> = out.iter().flat_map(|v| v.to_le_bytes()).collect();
        std::fs::write(std::env::var("TIMEGEM_LISTEN").unwrap(), bytes).unwrap();
    }
}

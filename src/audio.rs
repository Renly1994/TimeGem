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
// 时间轴按 AAC 包的长度划分成格，整段无声的格不占内存。
const GRID: i64 = PACKET as i64;
const BLOCK: usize = PACKET as usize * 2;
// 连续安静这么多格（约 1 秒）后停下编码器，有声音时再开始。
const QUIET: i64 = 47;

// 100 纳秒时刻与采样序号的换算。
fn sample_at(t: i64) -> i64 {
    t * 3 / 625
}

// 一段声音，按格号从小到大排列，缺少的格即静音。
// 大部分是压缩包，只有最近几格和压缩不可用时才是原始采样。
#[derive(Clone, Default)]
pub struct Track {
    packets: Vec<(i64, Arc<[u8]>)>,
    raw: Vec<(i64, Arc<[i16]>)>,
    config: Arc<[u8]>,
}
impl Track {
    pub fn is_empty(&self) -> bool {
        self.packets.is_empty() && self.raw.is_empty()
    }
    pub fn trim(&mut self, start: i64) {
        let first = sample_at(start).div_euclid(GRID);
        self.packets.retain(|b| b.0 >= first - LEAD);
        self.raw.retain(|b| b.0 >= first);
    }
}

unsafe fn pcm_type() -> Result<IMFMediaType> {
    let ty = MFCreateMediaType()?;
    ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
    ty.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
    ty.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
    ty.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE as u32)?;
    ty.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
    ty.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, RATE as u32 * 4)?;
    ty.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
    Ok(ty)
}
unsafe fn aac_type() -> Result<IMFMediaType> {
    let ty = MFCreateMediaType()?;
    ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
    ty.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
    ty.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
    ty.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE as u32)?;
    ty.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
    ty.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 24_000)?;
    Ok(ty)
}
unsafe fn bytes_sample(data: &[u8], at: i64) -> Result<IMFSample> {
    let buffer = MFCreateMemoryBuffer(data.len() as u32)?;
    let mut target = std::ptr::null_mut();
    buffer.Lock(&mut target, None, None)?;
    slice::from_raw_parts_mut(target, data.len()).copy_from_slice(data);
    buffer.Unlock()?;
    buffer.SetCurrentLength(data.len() as u32)?;
    let sample = MFCreateSample()?;
    sample.AddBuffer(&buffer)?;
    sample.SetSampleTime(at * SECOND / RATE)?;
    sample.SetSampleDuration(GRID * SECOND / RATE)?;
    Ok(sample)
}
// 取出变换器里所有已完成的输出。
unsafe fn collect(mft: &IMFTransform, info: &mut MFT_OUTPUT_STREAM_INFO, mut take: impl FnMut(&[u8])) -> Result<()> {
    loop {
        match transform_into(mft, 0, info, 8192) {
            Ok(sample) => {
                let buffer = sample.ConvertToContiguousBuffer()?;
                let (mut data, mut n) = (std::ptr::null_mut(), 0);
                buffer.Lock(&mut data, None, Some(&mut n))?;
                take(slice::from_raw_parts(data, n as usize));
                buffer.Unlock()?;
            }
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                mft.SetOutputType(0, &pcm_type()?, 0)?;
                *info = mft.GetOutputStreamInfo(0)?;
            }
            Err(e) => return Err(e),
        }
    }
}

// 录制时的连续编码器，从某一格开始，逐格送入。
struct Press {
    mft: IMFTransform,
    info: MFT_OUTPUT_STREAM_INFO,
    config: Arc<[u8]>,
    fed: i64,
    done: i64,
    quiet: i64,
}
// 系统的音频变换器可以在任意多线程套间的线程上使用，访问由外层的锁保证互斥。
unsafe impl Send for Press {}
impl Press {
    unsafe fn new(at: i64) -> Result<Self> {
        let mft: IMFTransform = CoCreateInstance(&AACMFTEncoder, None, CLSCTX_INPROC_SERVER)?;
        mft.SetInputType(0, &pcm_type()?, 0)?;
        mft.SetOutputType(0, &aac_type()?, 0)?;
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
        Ok(Self { mft, info, config: blob.into(), fed: at, done: at, quiet: 0 })
    }
    unsafe fn feed(&mut self, pcm: &[i16], out: &mut VecDeque<(i64, Arc<[u8]>)>) -> Result<()> {
        let data = slice::from_raw_parts(pcm.as_ptr().cast::<u8>(), size_of_val(pcm));
        self.mft.ProcessInput(0, &bytes_sample(data, self.fed * GRID)?, 0)?;
        self.fed += 1;
        self.pull(out)
    }
    unsafe fn pull(&mut self, out: &mut VecDeque<(i64, Arc<[u8]>)>) -> Result<()> {
        let done = &mut self.done;
        collect(&self.mft, &mut self.info, |data| {
            out.push_back((*done, data.into()));
            *done += 1;
        })
    }
    unsafe fn finish(mut self, out: &mut VecDeque<(i64, Arc<[u8]>)>) -> Result<()> {
        self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)?;
        self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)?;
        self.pull(out)
    }
}

// 解码要从前面几格开始热身，AAC 相邻的包彼此重叠。
const LEAD: i64 = 3;
struct Unpress {
    mft: IMFTransform,
    info: MFT_OUTPUT_STREAM_INFO,
}
unsafe impl Send for Unpress {}
impl Unpress {
    unsafe fn new(config: &[u8]) -> Result<Self> {
        let mft: IMFTransform = CoCreateInstance(&CLSID_MSAACDecMFT, None, CLSCTX_INPROC_SERVER)?;
        let input = aac_type()?;
        input.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
        input.SetBlob(&MF_MT_USER_DATA, config)?;
        mft.SetInputType(0, &input, 0)?;
        mft.SetOutputType(0, &pcm_type()?, 0)?;
        let info = mft.GetOutputStreamInfo(0)?;
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        Ok(Self { mft, info })
    }
    // 解码一串连续的包，返回首尾相接的采样。
    unsafe fn run(&mut self, packets: &[(i64, Arc<[u8]>)]) -> Result<Vec<i16>> {
        self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0)?;
        self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        let mut out = Vec::with_capacity(packets.len() * BLOCK);
        let mut take = |data: &[u8]| out.extend(data.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])));
        for (at, data) in packets {
            self.mft.ProcessInput(0, &bytes_sample(data, at * GRID)?, 0)?;
            collect(&self.mft, &mut self.info, &mut take)?;
        }
        self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)?;
        self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)?;
        collect(&self.mft, &mut self.info, &mut take)?;
        Ok(out)
    }
}

// 读取时每次解开一小页（约 0.17 秒），留几页备用。倒放会在相距较远的两处交替读取。
const PAGE: i64 = 8;
const PAGES: usize = 6;
struct Reader {
    track: Track,
    decoder: Option<Unpress>,
    pages: VecDeque<(i64, Option<Vec<i16>>)>,
}
impl Reader {
    fn new(track: Track) -> Self {
        Self { track, decoder: None, pages: VecDeque::new() }
    }
    fn at(&mut self, n: i64) -> [f32; 2] {
        const SPAN: i64 = GRID * PAGE;
        let page = n.div_euclid(SPAN);
        let i = match self.pages.iter().position(|p| p.0 == page) {
            Some(i) => i,
            None => {
                if self.pages.len() == PAGES {
                    self.pages.pop_front();
                }
                let data = self.load(page);
                self.pages.push_back((page, data));
                self.pages.len() - 1
            }
        };
        let Some(data) = &self.pages[i].1 else { return [0.; 2] };
        let k = n.rem_euclid(SPAN) as usize * 2;
        [data[k] as f32, data[k + 1] as f32]
    }
    fn load(&mut self, page: i64) -> Option<Vec<i16>> {
        let (first, last) = (page * PAGE, (page + 1) * PAGE);
        let within = |list: &[(i64, Arc<[u8]>)], a: i64, b: i64| {
            list.partition_point(|p| p.0 < a)..list.partition_point(|p| p.0 < b)
        };
        let range = within(&self.track.packets, first - LEAD, last + 1);
        let raw: Vec<_> = self.track.raw.iter().filter(|b| (first..last).contains(&b.0)).cloned().collect();
        if range.is_empty() && raw.is_empty() {
            return None;
        }
        let mut page = vec![0i16; BLOCK * PAGE as usize];
        let packets = self.track.packets[range].to_vec();
        for run in packets.chunk_by(|a, b| a.0 + 1 == b.0) {
            if self.decoder.is_none() {
                self.decoder = unsafe { Unpress::new(&self.track.config) }.ok();
            }
            let Some(pcm) = self.decoder.as_mut().and_then(|d| unsafe { d.run(run) }.ok()) else { continue };
            for (i, block) in pcm.chunks_exact(BLOCK).enumerate() {
                let slot = run[0].0 + i as i64;
                if (first..last).contains(&slot) && i < run.len() {
                    page[(slot - first) as usize * BLOCK..][..BLOCK].copy_from_slice(block);
                }
            }
        }
        for (slot, block) in raw {
            page[(slot - first) as usize * BLOCK..][..BLOCK].copy_from_slice(&block);
        }
        Some(page)
    }
}

// 录制中的环形缓存。
pub struct Tape {
    packets: VecDeque<(i64, Arc<[u8]>)>,
    raw: VecDeque<(i64, Arc<[i16]>)>,
    config: Arc<[u8]>,
    press: Option<Press>,
    // 系统没有音频编码器时，保留原始采样。
    plain: bool,
    open: Vec<i16>,
    slot: i64,
    cursor: i64,
    keep: i64,
}
impl Tape {
    pub fn new(seconds: u32) -> Self {
        Self {
            packets: VecDeque::new(),
            raw: VecDeque::new(),
            config: Arc::from([]),
            press: None,
            plain: false,
            open: vec![0; BLOCK],
            slot: i64::MIN,
            cursor: i64::MIN / 2,
            keep: (seconds as i64 + 2) * RATE,
        }
    }
    #[cfg(test)]
    fn plain(seconds: u32) -> Self {
        Self { plain: true, ..Self::new(seconds) }
    }
    #[cfg(test)]
    fn bytes(&self) -> usize {
        self.packets.iter().map(|p| p.1.len() + 40).sum::<usize>() + self.raw.len() * (BLOCK * 2 + 40)
    }
    // at 为首个采样的时刻。相邻数据包的时间戳会有细微抖动，误差不大时直接首尾相接，避免爆音。
    pub fn write(&mut self, at: i64, pcm: &[i16]) {
        let mut at = sample_at(at);
        if (at - self.cursor).abs() < RATE / 50 {
            at = self.cursor;
        } else if self.slot != i64::MIN {
            at = at.max(self.slot * GRID);
        }
        let mut rest = pcm;
        while !rest.is_empty() {
            let slot = at.div_euclid(GRID);
            if slot != self.slot {
                self.close();
                self.slot = slot;
            }
            let from = at.rem_euclid(GRID) as usize * 2;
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
        if self.slot == i64::MIN {
            return;
        }
        let block = self.pending();
        if !self.plain && unsafe { self.compress(block.is_none()) }.is_err() {
            // 编码器出错后不再使用，已压缩的部分仍然有效。
            self.plain = true;
            self.press = None;
        }
        self.raw.extend(block);
        // 压缩包已经覆盖到的原始采样可以丢掉，多留两格给解码器收尾。
        if let Some(p) = &self.press {
            let done = p.done - 2;
            while self.raw.front().is_some_and(|b| b.0 < done) && !self.plain {
                self.raw.pop_front();
            }
        }
        self.open.fill(0);
    }
    unsafe fn compress(&mut self, silent: bool) -> Result<()> {
        if let Some(p) = &mut self.press {
            let gap = self.slot - p.fed;
            if (1..=QUIET).contains(&gap) {
                let blank = [0i16; BLOCK];
                for _ in 0..gap {
                    p.feed(&blank, &mut self.packets)?;
                }
                p.quiet += gap;
            }
            if gap != 0 && self.slot != p.fed || p.quiet >= QUIET {
                self.rest()?;
            }
        }
        if self.press.is_none() {
            if silent {
                return Ok(());
            }
            // 刚停下就又有声音时，上一段收尾的静音会与新的开头重叠，去掉重叠的部分，格号才始终递增。
            while self.packets.back().is_some_and(|b| b.0 >= self.slot - 2) {
                self.packets.pop_back();
            }
            // 解码器要靠前一个包才能还原后一个，先送两格静音垫底。
            let mut p = Press::new(self.slot - 2)?;
            for _ in 0..2 {
                p.feed(&[0; BLOCK], &mut self.packets)?;
            }
            self.config = p.config.clone();
            self.press = Some(p);
        }
        let p = self.press.as_mut().unwrap();
        p.quiet = if silent { p.quiet + 1 } else { 0 };
        p.feed(&self.open, &mut self.packets)
    }
    unsafe fn rest(&mut self) -> Result<()> {
        match self.press.take() {
            Some(p) => p.finish(&mut self.packets),
            None => Ok(()),
        }
    }
    pub fn clear(&mut self) {
        self.packets = VecDeque::new();
        self.raw = VecDeque::new();
        self.press = None;
        self.open.fill(0);
        self.slot = i64::MIN;
    }
    pub fn expire(&mut self, t: i64) {
        let cutoff = sample_at(t) - self.keep;
        // 静音后可能再也没有新包来封存最后一块。
        if self.slot != i64::MIN && (self.slot + 1) * GRID < cutoff {
            self.open.fill(0);
            self.slot = i64::MIN;
        }
        let cut = cutoff.div_euclid(GRID);
        while self.packets.front().is_some_and(|b| b.0 + 1 < cut) {
            self.packets.pop_front();
        }
        while self.raw.front().is_some_and(|b| b.0 + 1 < cut) {
            self.raw.pop_front();
        }
    }
    pub fn snapshot(&mut self, start: i64, end: i64) -> Track {
        self.expire(end);
        let last = sample_at(end).div_euclid(GRID);
        let mut track = Track {
            packets: self.packets.iter().filter(|b| b.0 <= last + 1).cloned().collect(),
            raw: self.raw.iter().cloned().chain(self.pending()).filter(|b| b.0 <= last).collect(),
            config: self.config.clone(),
        };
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
            let _media = Media::init();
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
    // 片段零秒对应的时刻，以及播放速度。
    Forward(i64, f64),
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
            Motion::Forward(start, rate) if rate != 1. => {
                let p = (tau - sample_at(start)) as f64 * rate;
                if p >= 0. && p < self.length as f64 { self.read(p) } else { [0.; 2] }
            }
            Motion::Forward(start, _) => {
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
    let mut press = Press::new(0)?;
    let samples = sample_at(clip.duration());
    let first = sample_at(clip.start);
    let mut reader = Reader::new(clip.sound.clone());
    let mut packets = VecDeque::with_capacity((samples / GRID) as usize + 3);
    let mut block = [0i16; BLOCK];
    let mut at = 0;
    while at < samples {
        for (i, out) in block.chunks_exact_mut(2).enumerate() {
            let n = at + i as i64;
            let v = if n < samples { reader.at(first + n) } else { [0.; 2] };
            out[0] = v[0] as i16;
            out[1] = v[1] as i16;
        }
        press.feed(&block, &mut packets)?;
        at += GRID;
    }
    let config = press.config[12..].to_vec();
    press.finish(&mut packets)?;
    if packets.is_empty() {
        return Err(Error::new(E_FAIL, "音频编码没有输出"));
    }
    Ok(Aac { config, packets: packets.into_iter().map(|p| p.1.to_vec()).collect() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn linear(u: f64) -> (f64, f64) {
        (u, 1.)
    }
    fn clip(seconds: i64, wave: impl Fn(i64) -> i16) -> Clip {
        let mut tape = Tape::plain(60);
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
        let mut tape = Tape::plain(60);
        tape.write(0, &[5; 960]);
        tape.write(70 * SECOND, &[6; 960]);
        assert_eq!(tape.snapshot(0, 70 * SECOND).raw.len(), 1);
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
        assert_eq!(tape.raw.len(), 0);
        assert!(tape.pending().is_some());
    }
    #[test]
    fn forward_matches_the_recording() {
        let c = clip(1, |n| (n % 20_000) as i16);
        let mut m = Mixer::new(&c, linear);
        let start = 400 * SECOND;
        for n in [0, 1, 4799, 4800, 47_999] {
            assert_eq!(m.sample(Motion::Forward(start, 1.), sample_at(start) + n)[0], (n % 20_000) as f32);
        }
        assert_eq!(m.sample(Motion::Forward(start, 1.), sample_at(start) + RATE)[0], 0.);
        assert_eq!(m.sample(Motion::Silent, sample_at(start) + 100)[0], 0.);
    }
    #[test]
    fn slow_playback_stretches_the_recording() {
        let c = clip(1, |n| (n / 4) as i16);
        let mut m = Mixer::new(&c, linear);
        let start = 400 * SECOND;
        let v = m.sample(Motion::Forward(start, 0.5), sample_at(start) + 20_000)[0];
        assert!((v - 2500.).abs() < 2.);
        assert_eq!(m.sample(Motion::Forward(start, 2.), sample_at(start) + 24_001)[0], 0.);
    }
    // 压缩后再解开，位置必须与原来逐个采样对齐，页与页之间不能断开。
    #[test]
    fn compressed_sound_stays_aligned() {
        let _com = Apartment::init().unwrap();
        let _media = Media::init().unwrap();
        // 扫频信号，错开几个采样就会明显不同。
        let wave = |n: i64| {
            let t = n as f64 / RATE as f64;
            ((t * (300. + 160. * t) * std::f64::consts::TAU).sin() * 9000.) as i16
        };
        let mut tape = Tape::new(60);
        let write = |tape: &mut Tape, from: i64, to: i64| {
            for a in (from..to).step_by(480) {
                let pcm: Vec<i16> = (a..a + 480).flat_map(|n| [wave(n); 2]).collect();
                tape.write(a * 625 / 3 + 1, &pcm);
            }
        };
        // 中间静音 3 秒，编码器会停下再重新开始。
        write(&mut tape, 480 * 3, RATE * 4);
        write(&mut tape, RATE * 7, RATE * 9);
        assert!(!tape.plain && tape.bytes() < 220_000, "{}", tape.bytes());
        let mut r = Reader::new(tape.snapshot(0, 9 * SECOND));
        let mut error = |from: i64, to: i64, shift: i64| {
            let (mut e, mut p) = (0f64, 0f64);
            for n in from..to {
                let (a, b) = (r.at(n)[0] as f64, wave(n + shift) as f64);
                (e, p) = (e + (a - b).powi(2), p + b * b);
            }
            (e / p).sqrt()
        };
        for (a, b) in [(1440, 9000), (RATE, RATE * 3), (RATE * 4 - 9000, RATE * 4 - 10), (RATE * 7, RATE * 7 + 9000), (RATE * 9 - 9000, RATE * 9 - 10)] {
            assert!(error(a, b, 0) < 0.05, "{a}..{b} {:.3}", error(a, b, 0));
        }
        assert!((RATE * 5..RATE * 6).all(|n| r.at(n)[0].abs() < 4.));
    }
    // 安静约 1 秒时编码器刚好停下，此时马上又有声音，格号仍须逐个递增。
    #[test]
    fn sound_may_return_just_as_the_encoder_rests() {
        let _com = Apartment::init().unwrap();
        let _media = Media::init().unwrap();
        for quiet in QUIET - 2..QUIET + 5 {
            let mut tape = Tape::new(60);
            for i in 0..quiet + 60 {
                let loud = i < 30 || i >= 30 + quiet;
                let pcm = vec![if loud { 4000 } else { 0 }; BLOCK];
                // 用时刻反推的采样序号可能差一个，多加一点避免取整落到前一格。
                tape.write(i * GRID * 625 / 3 + 1, &pcm);
            }
            let slots: Vec<_> = tape.packets.iter().map(|p| p.0).collect();
            assert!(!tape.plain && slots.windows(2).all(|w| w[0] < w[1]), "{quiet} {slots:?}");
        }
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

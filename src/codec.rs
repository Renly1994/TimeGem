use crate::{
    gpu::{require, Device},
    video::{compatible, Frame, Profile, SECOND},
};
use std::{
    mem::ManuallyDrop,
    ptr, slice,
    sync::{mpsc::Sender, Arc},
};
use windows::{
    core::{implement, Error, IUnknownImpl, Interface, Ref, Result, GUID, HRESULT},
    Win32::{
        Foundation::{E_FAIL, E_NOTIMPL},
        Graphics::Dxgi::IDXGIDevice,
        Media::MediaFoundation::*,
        System::{Com::CoTaskMemFree, Variant::*, WinRT::*},
    },
};

pub struct Apartment;
impl Apartment {
    pub fn init() -> Result<Self> {
        unsafe {
            RoInitialize(RO_INIT_MULTITHREADED)?;
        }
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() }
    }
}

pub struct Media;
impl Media {
    pub fn init() -> Result<Self> {
        unsafe {
            MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
        }
        Ok(Self)
    }
}
impl Drop for Media {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
        }
    }
}

pub unsafe fn media_type(format: &GUID, w: u32, h: u32, fps: u32) -> Result<IMFMediaType> {
    let ty = MFCreateMediaType()?;
    let pair = |a: u32, b: u32| u64::from(a) << 32 | u64::from(b);
    ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    ty.SetGUID(&MF_MT_SUBTYPE, format)?;
    ty.SetUINT64(&MF_MT_FRAME_SIZE, pair(w, h))?;
    ty.SetUINT64(&MF_MT_FRAME_RATE, pair(fps, 1))?;
    ty.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
    ty.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
    Ok(ty)
}

pub unsafe fn attr(count: u32) -> Result<IMFAttributes> {
    let mut attr = None;
    MFCreateAttributes(&mut attr, count)?;
    require(attr)
}

// 返回编码器是否接受了这项设置。
unsafe fn codec_value(api: &Option<ICodecAPI>, key: &GUID, v: u32, flag: bool) -> bool {
    api.as_ref().is_some_and(|api| {
        let mut var = VARIANT::default();
        let val = &mut *var.Anonymous.Anonymous;
        if flag {
            val.vt = VT_BOOL;
            val.Anonymous.boolVal = (v != 0).into();
        } else {
            val.vt = VT_UI4;
            val.Anonymous.ulVal = v;
        }
        api.SetValue(key, &var).is_ok()
    })
}

#[derive(Debug)]
pub enum Signal {
    Frame,
    // 编码器的通知带有编号。中途换过编码器后，旧编码器迟到的通知不再理会。
    Need(u32),
    Output(u32),
    Closed,
    Stop,
    Fault(u32, HRESULT),
}

// 编码器通知与新画面共用一条等待队列。没有新画面时整个采集线程休眠。
#[implement(IMFAsyncCallback)]
struct Callback {
    src: IMFMediaEventGenerator,
    tx: Sender<Signal>,
    id: u32,
}
impl IMFAsyncCallback_Impl for Callback_Impl {
    fn GetParameters(&self, _: *mut u32, _: *mut u32) -> Result<()> {
        Err(Error::from_hresult(E_NOTIMPL))
    }
    fn Invoke(&self, value: Ref<IMFAsyncResult>) -> Result<()> {
        let run = || unsafe {
            let event = self.src.EndGetEvent(value.ok()?)?;
            event.GetStatus()?.ok()?;
            let kind = event.GetType()?;
            let signal = if kind == METransformNeedInput.0 as u32 {
                Some(Signal::Need(self.id))
            } else if kind == METransformHaveOutput.0 as u32 {
                Some(Signal::Output(self.id))
            } else if kind == MEError.0 as u32 {
                return Err(Error::from_hresult(E_FAIL));
            } else {
                None
            };
            if let Some(s) = signal {
                if self.tx.send(s).is_err() {
                    return Ok(());
                }
            }
            let this: IMFAsyncCallback = self.to_interface();
            self.src.BeginGetEvent(&this, None)
        };
        if let Err(e) = run() {
            let _ = self.tx.send(Signal::Fault(self.id, e.code()));
        }
        Ok(())
    }
}

pub unsafe fn transform_output(mft: &IMFTransform, id: u32, info: &MFT_OUTPUT_STREAM_INFO) -> Result<IMFSample> {
    transform_into(mft, id, info, 1 << 20)
}
// least 为输出缓冲的最小字节数。画面的压缩包大小不定，需要留足空间；声音包很小。
pub unsafe fn transform_into(
    mft: &IMFTransform,
    id: u32,
    info: &MFT_OUTPUT_STREAM_INFO,
    least: u32,
) -> Result<IMFSample> {
    let mut output = MFT_OUTPUT_DATA_BUFFER { dwStreamID: id, ..Default::default() };
    if info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 == 0 {
        let buf = MFCreateMemoryBuffer(info.cbSize.max(least))?;
        let sample = MFCreateSample()?;
        sample.AddBuffer(&buf)?;
        output.pSample = ManuallyDrop::new(Some(sample));
    }
    let mut status = 0;
    let hr = mft.ProcessOutput(0, std::slice::from_mut(&mut output), &mut status);
    let sample = ManuallyDrop::take(&mut output.pSample);
    ManuallyDrop::drop(&mut output.pEvents);
    hr?;
    require(sample)
}

pub struct Encoder {
    activation: IMFActivate,
    pub mft: IMFTransform,
    controls: Option<ICodecAPI>,
    info: MFT_OUTPUT_STREAM_INFO,
    input: u32,
    output: u32,
    pub id: u32,
    // 是否按固定码率编码。否则按画面内容决定：静止时很省，复杂时多用。
    pub capped: bool,
}
// 与固定码率相比清晰度基本一致，文字和滚动画面的体积只有几分之一。
const QUALITY: u32 = 80;

// 能否在录制中途切换码率方式：两种方式各编一帧，比较解码参数。
// 有的显卡会改变参数，前后两段就无法放进同一个视频，这时始终使用固定码率。结果在本进程内不变。
pub fn switchable(g: &Device, size: (u32, u32), p: Profile) -> bool {
    static KNOWN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *KNOWN.get_or_init(|| unsafe {
        let first = |capped: bool| -> Result<Arc<[u8]>> {
            let (tx, rx) = std::sync::mpsc::channel();
            let mut enc = Encoder::open(g, size, p, &tx, 0, capped)?;
            if enc.capped != capped {
                return Err(Error::new(E_FAIL, "不支持按画质编码"));
            }
            let proc = g.processor(size, size, p.fps(), true)?;
            let slot = g.surface(&proc, size.0, size.1)?;
            let mut sent = false;
            loop {
                match rx.recv_timeout(std::time::Duration::from_secs(1)).map_err(|_| Error::from_hresult(E_FAIL))? {
                    Signal::Need(_) if !sent => {
                        sent = true;
                        enc.submit(&slot.sample(0, SECOND / p.fps() as i64)?, true)?;
                        enc.drain()?;
                    }
                    Signal::Output(_) => {
                        if let Some(f) = enc.read()? {
                            return Ok(f.data);
                        }
                    }
                    Signal::Fault(_, code) => return Err(Error::from_hresult(code)),
                    _ => {}
                }
            }
        };
        matches!((first(false), first(true)), (Ok(a), Ok(b)) if compatible(&a, &b))
    })
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            let _ = self.activation.ShutdownObject();
        }
    }
}

impl Encoder {
    pub unsafe fn open(
        g: &Device,
        size: (u32, u32),
        p: Profile,
        tx: &Sender<Signal>,
        id: u32,
        capped: bool,
    ) -> Result<Self> {
        let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
        let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
        let (mut list, mut count) = (ptr::null_mut(), 0);
        let filter = attr(1)?;
        let luid = g.d3d.cast::<IDXGIDevice>()?.GetAdapter()?.GetDesc()?.AdapterLuid;
        let mut raw = [0u8; 8];
        raw[..4].copy_from_slice(&luid.LowPart.to_le_bytes());
        raw[4..].copy_from_slice(&luid.HighPart.to_le_bytes());
        filter.SetBlob(&MFT_ENUM_ADAPTER_LUID, &raw)?;
        let flags = MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER;
        let result = MFTEnum2(
            MFT_CATEGORY_VIDEO_ENCODER,
            flags,
            Some(&input),
            Some(&output),
            &filter,
            &mut list,
            &mut count,
        );
        if result.is_err() || count == 0 {
            CoTaskMemFree(Some(list.cast()));
            list = ptr::null_mut();
            MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, flags, Some(&input), Some(&output), &mut list, &mut count)?;
        }
        let mut available = Vec::new();
        if !list.is_null() {
            for ptr in slice::from_raw_parts_mut(list, count as usize) {
                if let Some(a) = ptr.take() {
                    available.push(a)
                }
            }
            CoTaskMemFree(Some(list.cast()));
        }
        let mut last = Error::new(E_FAIL, "未找到 H.264 硬件编码器，请检查显卡驱动");
        for a in available {
            let mft: IMFTransform = match a.ActivateObject() {
                Ok(m) => m,
                Err(e) => {
                    last = e;
                    continue;
                }
            };
            let mut enc = Self {
                activation: a,
                controls: mft.cast().ok(),
                mft,
                input: 0,
                output: 0,
                id,
                capped,
                info: Default::default(),
            };
            match enc.setup(g, size, p, tx) {
                Ok(()) => return Ok(enc),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    unsafe fn setup(&mut self, g: &Device, (w, h): (u32, u32), p: Profile, tx: &Sender<Signal>) -> Result<()> {
        let m = &self.mft;
        m.GetAttributes()?.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
        let _ = m.GetStreamIDs(std::slice::from_mut(&mut self.input), std::slice::from_mut(&mut self.output));
        m.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, g.manager.as_raw() as usize)?;
        codec_value(&self.controls, &CODECAPI_AVLowLatencyMode, 1, true);
        let mode = |m: eAVEncCommonRateControlMode| {
            codec_value(&self.controls, &CODECAPI_AVEncCommonRateControlMode, m.0 as u32, false)
        };
        // 不支持按画质编码的显卡，退回固定码率。
        self.capped = self.capped
            || !mode(eAVEncCommonRateControlMode_Quality)
            || !codec_value(&self.controls, &CODECAPI_AVEncCommonQuality, QUALITY, false);
        if self.capped {
            mode(eAVEncCommonRateControlMode_UnconstrainedVBR);
        }
        codec_value(&self.controls, &CODECAPI_AVEncCommonMeanBitRate, p.bitrate(), false);
        codec_value(&self.controls, &CODECAPI_AVEncMPVGOPSize, p.fps(), false);
        codec_value(&self.controls, &CODECAPI_AVEncMPVDefaultBPictureCount, 0, false);
        let out = media_type(&MFVideoFormat_H264, w, h, p.fps())?;
        out.SetUINT32(&MF_MT_AVG_BITRATE, p.bitrate())?;
        out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
        out.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        out.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        out.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
        m.SetOutputType(self.output, &out, 0)?;
        let input = media_type(&MFVideoFormat_NV12, w, h, p.fps())?;
        input.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
        input.SetUINT32(&MF_MT_DEFAULT_STRIDE, w)?;
        m.SetInputType(self.input, &input, 0)?;
        self.info = m.GetOutputStreamInfo(self.output)?;
        let src = m.cast::<IMFMediaEventGenerator>()?;
        let cb: IMFAsyncCallback = Callback { src: src.clone(), tx: tx.clone(), id: self.id }.into();
        src.BeginGetEvent(&cb, None)?;
        m.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        m.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
    }
    pub unsafe fn submit(&self, sample: &IMFSample, force: bool) -> Result<()> {
        if force {
            codec_value(&self.controls, &CODECAPI_AVEncVideoForceKeyFrame, 1, false);
        }
        self.mft.ProcessInput(self.input, sample, 0)
    }
    pub unsafe fn drain(&self) -> Result<()> {
        self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)
    }
    pub unsafe fn read(&mut self) -> Result<Option<Frame>> {
        let sample = match transform_output(&self.mft, self.output, &self.info) {
            Ok(s) => s,
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                let ty = self.mft.GetOutputAvailableType(self.output, 0)?;
                self.mft.SetOutputType(self.output, &ty, 0)?;
                self.info = self.mft.GetOutputStreamInfo(self.output)?;
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        let pts = sample.GetSampleTime()?;
        let key = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
        let buf = sample.ConvertToContiguousBuffer()?;
        let (mut ptr, mut size) = (ptr::null_mut(), 0);
        buf.Lock(&mut ptr, None, Some(&mut size))?;
        let data = if size > 0 { Some(Arc::from(slice::from_raw_parts(ptr, size as usize))) } else { None };
        buf.Unlock()?;
        Ok(data.map(|data| Frame { time: pts, key, data }))
    }
}

use crate::{
    codec::{media_type, transform_output},
    gpu::{Device, Processor},
    stage::Picture,
    video::{nals, now, Clip, Frame, SECOND},
};
use std::{collections::VecDeque, ptr, slice};
use windows::{
    core::{Error, Interface, Result},
    Win32::{
        Foundation::E_FAIL,
        Graphics::{Direct3D11::*, Dxgi::Common::*},
        Media::MediaFoundation::*,
        System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER},
    },
};

struct Decoder {
    transform: IMFTransform,
    info: MFT_OUTPUT_STREAM_INFO,
    dims: (u32, u32),
    fed: usize,
    decoded: usize,
    interval: i64,
    draining: bool,
}

impl Decoder {
    unsafe fn new(g: &Device, clip: &Clip, hw: bool) -> Result<Self> {
        let transform: IMFTransform = CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)?;
        let attrs = transform.GetAttributes()?;
        let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
        if hw && attrs.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) != 0 {
            transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, g.manager.as_raw() as usize)?;
        }
        let input = media_type(&MFVideoFormat_H264, clip.width, clip.height, clip.fps)?;
        transform.SetInputType(0, &input, 0)?;
        let mut d = Self {
            transform,
            info: Default::default(),
            dims: (clip.width, clip.height),
            fed: 0,
            decoded: 0,
            interval: SECOND / clip.fps as i64,
            draining: false,
        };
        d.output_type()?;
        d.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        d.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        Ok(d)
    }
    unsafe fn output_type(&mut self) -> Result<()> {
        for i in 0..32 {
            let ty = self.transform.GetOutputAvailableType(0, i)?;
            if ty.GetGUID(&MF_MT_SUBTYPE)? != MFVideoFormat_NV12 {
                continue;
            }
            self.transform.SetOutputType(0, &ty, 0)?;
            let size = ty.GetUINT64(&MF_MT_FRAME_SIZE)?;
            self.dims = ((size >> 32) as u32, size as u32);
            self.info = self.transform.GetOutputStreamInfo(0)?;
            return Ok(());
        }
        Err(Error::new(E_FAIL, "解码器不支持 NV12"))
    }
    unsafe fn reset(&mut self, idx: usize) -> Result<()> {
        self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0)?;
        self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        self.fed = idx;
        self.decoded = idx;
        self.draining = false;
        Ok(())
    }
    unsafe fn input(&self, f: &Frame, header: &[u8]) -> Result<()> {
        let extra = if f.key && !nals(&f.data).take(3).any(|n| n[0] & 31 == 7) { header } else { &[] };
        let size = extra.len() + f.data.len();
        let buffer = MFCreateMemoryBuffer(size as u32)?;
        let mut target = ptr::null_mut();
        buffer.Lock(&mut target, None, None)?;
        let view = slice::from_raw_parts_mut(target, size);
        view[..extra.len()].copy_from_slice(extra);
        view[extra.len()..].copy_from_slice(&f.data);
        buffer.Unlock()?;
        buffer.SetCurrentLength(size as u32)?;
        let s = MFCreateSample()?;
        s.AddBuffer(&buffer)?;
        s.SetSampleTime(self.fed as i64 * self.interval)?;
        s.SetSampleDuration(self.interval)?;
        if f.key {
            s.SetUINT32(&MFSampleExtension_CleanPoint, 1)?;
        }
        self.transform.ProcessInput(0, &s, 0)
    }
    unsafe fn next(&mut self, frames: &[Frame], header: &[u8]) -> Result<IMFSample> {
        loop {
            if self.fed > self.decoded {
                match transform_output(&self.transform, 0, &self.info) {
                    Ok(s) => {
                        self.decoded += 1;
                        return Ok(s);
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        self.output_type()?;
                        continue;
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {}
                    Err(e) => return Err(e),
                }
            }
            if self.draining {
                return Err(Error::new(E_FAIL, "未能解码回看画面"));
            }
            if let Some(frame) = frames.get(self.fed) {
                self.input(frame, header)?;
                self.fed += 1;
            } else {
                self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)?;
                self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)?;
                self.draining = true;
            }
        }
    }
}
impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
        }
    }
}

// 倒流样张：在整段时间上均匀取样，按关键帧分组从后往前解码，相邻两张在着色器里混合。
const MOMENTS: usize = 72;
struct Rewind {
    // 每个时刻对应 shots 中的哪一张。静止画面的多个时刻共用一张。
    moments: Vec<usize>,
    shots: Vec<Option<Picture>>,
    // (所在关键帧, 目标帧, 样张序号)，按解码顺序排列。
    queue: VecDeque<(usize, usize, usize)>,
    group: Option<usize>,
    proc: Processor,
    size: (u32, u32),
}

// 直接消费内存中的 H.264 包。播放器不临时生成 MP4，不把十分钟的视频解码到内存。
pub struct Player {
    decoder: Decoder,
    gpu: Device,
    proc: Processor,
    view: ID3D11VideoProcessorOutputView,
    pub sharp: Picture,
    upload: Option<ID3D11Texture2D>,
    rewind: Option<Rewind>,
    hardware: bool,
    visible: Option<usize>,
}

fn frame_at(c: &Clip, position: i64) -> usize {
    c.frames.partition_point(|f| f.time <= c.start + position).saturating_sub(1)
}

fn rewind_frame(c: &Clip, position: i64) -> usize {
    let f = frame_at(c, position);
    if c.duration() <= 45 * SECOND {
        return f;
    }
    // 长片段优先取关键帧，起点前用于解码的画面不能作为倒流样张。
    let key = c.key_before(c.frames[f].time);
    if c.frames[key].time < c.start { frame_at(c, 0) } else { key }
}

impl Player {
    pub unsafe fn new(c: &Clip, device: ID3D11Device) -> Result<Self> {
        let gpu = Device::bind(device)?;
        let shape = (c.width, c.height);
        let proc = gpu.processor(shape, shape, c.fps, false)?;
        let sharp = Picture::new(&gpu.d3d, c.width, c.height)?;
        let view = gpu.output_view(&proc, &sharp.tex)?;
        let (decoder, hardware) = match Decoder::new(&gpu, c, true) {
            Ok(d) => (d, true),
            Err(_) => (Decoder::new(&gpu, c, false)?, false),
        };
        let k = (960. / c.width.max(c.height) as f32).min(1.);
        let fit = |v: u32| ((v as f32 * k) as u32 & !1).max(2);
        let size = (fit(c.width), fit(c.height));
        let mut moments = Vec::with_capacity(MOMENTS);
        let mut targets: Vec<usize> = Vec::new();
        for i in 0..MOMENTS {
            let t = c.duration() as f64 * (1. - i as f64 / (MOMENTS - 1) as f64);
            let f = rewind_frame(c, t as i64);
            if targets.last() != Some(&f) {
                targets.push(f);
            }
            moments.push(targets.len() - 1);
        }
        let mut queue: Vec<_> =
            targets.iter().enumerate().map(|(i, &f)| (c.key_before(c.frames[f].time), f, i)).collect();
        queue.sort_by_key(|&(key, f, _)| (std::cmp::Reverse(key), f));
        let rewind = Rewind {
            moments,
            shots: targets.iter().map(|_| None).collect(),
            queue: queue.into(),
            group: None,
            proc: gpu.processor(shape, size, c.fps, false)?,
            size,
        };
        Ok(Self { gpu, proc, view, sharp, decoder, upload: None, rewind: Some(rewind), hardware, visible: None })
    }
    pub fn device(&self) -> &ID3D11Device {
        &self.gpu.d3d
    }

    unsafe fn blit(&mut self, sample: &IMFSample, small: Option<&ID3D11VideoProcessorOutputView>) -> Result<()> {
        let proc = match (small, &self.rewind) {
            (Some(_), Some(r)) => &r.proc,
            _ => &self.proc,
        };
        let view = small.unwrap_or(&self.view);
        let buf = sample.GetBufferByIndex(0)?;
        if let Ok(dx) = buf.cast::<IMFDXGIBuffer>() {
            let mut raw = ptr::null_mut();
            dx.GetResource(&ID3D11Texture2D::IID, &mut raw)?;
            let tex = ID3D11Texture2D::from_raw(raw);
            self.gpu.convert(proc, &tex, dx.GetSubresourceIndex()?, view)?;
        } else {
            // 某些驱动只提供系统内存的解码输出，此时仅在回看期间上传当前帧。
            let (w, h) = self.decoder.dims;
            if self.upload.is_none() {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: w,
                    Height: h,
                    ArraySize: 1,
                    MipLevels: 1,
                    Format: DXGI_FORMAT_NV12,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as _,
                    ..Default::default()
                };
                self.gpu.d3d.CreateTexture2D(&desc, None, Some(&mut self.upload))?;
            }
            let tex = self.upload.as_ref().ok_or_else(|| Error::from_hresult(E_FAIL))?;
            let mut data = ptr::null_mut();
            let mut len = 0;
            buf.Lock(&mut data, None, Some(&mut len))?;
            if len < w * h * 3 / 2 {
                buf.Unlock()?;
                return Err(Error::new(E_FAIL, "解码画面不完整"));
            }
            self.gpu.ctx.UpdateSubresource(tex, 0, None, data.cast(), w, len);
            buf.Unlock()?;
            self.gpu.convert(proc, tex, 0, view)?;
        }
        Ok(())
    }

    // 在时间预算内推进倒流样张的解码，不阻塞动画。
    pub fn prepare(&mut self, c: &Clip, budget: i64) -> Result<()> {
        let begin = now();
        while now() - begin < budget {
            match unsafe { self.advance(c) } {
                Ok(true) => {}
                Ok(false) => break,
                Err(_) if self.hardware => unsafe { self.software(c)? },
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
    unsafe fn advance(&mut self, c: &Clip) -> Result<bool> {
        let Some(r) = self.rewind.as_mut() else { return Ok(false) };
        let Some(&(key, target, slot)) = r.queue.front() else { return Ok(false) };
        if r.group != Some(key) {
            r.group = Some(key);
            self.visible = None;
            self.decoder.reset(key)?;
        }
        let sample = self.decoder.next(&c.frames, &c.header)?;
        if self.decoder.decoded <= target {
            return Ok(true);
        }
        let shot = Picture::new(&self.gpu.d3d, r.size.0, r.size.1)?;
        let view = self.gpu.output_view(&r.proc, &shot.tex)?;
        self.blit(&sample, Some(&view))?;
        if let Some(r) = self.rewind.as_mut() {
            r.shots[slot] = Some(shot);
            r.queue.pop_front();
        }
        Ok(true)
    }
    // 进度 0 为现在，1 为片段起点。返回相邻两张样张与混合比例；还没解码到时停在最近的一张。
    pub fn moment(&self, progress: f32) -> Option<(&Picture, &Picture, f32)> {
        let r = self.rewind.as_ref()?;
        let ready = r.moments.iter().take_while(|&&m| r.shots[m].is_some()).count();
        if ready == 0 {
            return None;
        }
        let at = (progress.clamp(0., 1.) * (r.moments.len() - 1) as f32).min((ready - 1) as f32);
        let (i, k) = (at as usize, at.fract());
        let shot = |i: usize| r.shots[r.moments[i.min(ready - 1)]].as_ref();
        Some((shot(i)?, shot(i + 1)?, k))
    }
    pub fn finish_rewind(&mut self) {
        self.rewind = None;
        self.visible = None;
    }

    unsafe fn software(&mut self, c: &Clip) -> Result<()> {
        self.hardware = false;
        self.visible = None;
        self.upload = None;
        self.decoder = Decoder::new(&self.gpu, c, false)?;
        if let Some(r) = self.rewind.as_mut() {
            r.group = None;
        }
        Ok(())
    }
    // 返回画面是否更新。
    pub fn render(&mut self, c: &Clip, position: i64) -> Result<bool> {
        let target = frame_at(c, position);
        if self.visible == Some(target) {
            return Ok(false);
        }
        unsafe {
            let result = self.decode(c, target);
            if result.is_err() && self.hardware {
                self.software(c)?;
                self.decode(c, target)?;
            } else {
                result?;
            }
        }
        Ok(true)
    }
    unsafe fn decode(&mut self, c: &Clip, target: usize) -> Result<()> {
        // 解码器被正常播放占用，倒流样张如需继续要重新定位。
        if let Some(r) = self.rewind.as_mut() {
            r.group = None;
        }
        if self.visible.is_none_or(|last| target < last || target > last + 12) {
            let first = c.key_before(c.frames[target].time);
            if self.decoder.fed != 0 || first != 0 {
                self.decoder.reset(first)?;
            }
        }
        while self.decoder.decoded < target {
            self.decoder.next(&c.frames, &c.header)?;
        }
        let frame = self.decoder.next(&c.frames, &c.header)?;
        self.blit(&frame, None)?;
        self.visible = Some(target);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewind_stays_inside_clip() {
        let frames = (0..4)
            .map(|i| Frame { time: i * SECOND / 2, key: i % 2 == 0, data: Default::default() })
            .collect();
        let clip = Clip { end: 60 * SECOND + SECOND / 2, frames, ..Default::default() }.tail(60);
        assert_eq!(rewind_frame(&clip, 0), 1);
        assert_eq!(rewind_frame(&clip, SECOND), 2);
    }
}

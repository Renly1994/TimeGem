use std::mem::ManuallyDrop;
use windows::{
    core::{Error, Interface, Result},
    Graphics::DirectX::Direct3D11::IDirect3DDevice,
    Win32::{
        Foundation::{E_FAIL, HMODULE, RECT},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_HARDWARE,
            Direct3D11::*,
            Dxgi::{Common::*, IDXGIDevice},
        },
        Media::MediaFoundation::*,
        System::WinRT::Direct3D11::CreateDirect3D11DeviceFromDXGIDevice,
    },
};

pub fn require<T>(v: Option<T>) -> Result<T> {
    v.ok_or_else(|| Error::from_hresult(E_FAIL))
}

// 保持比例居中放置。只差一两个像素是尺寸取整造成的，直接铺满。
fn fit(src: (u32, u32), dst: (u32, u32)) -> RECT {
    let k = (dst.0 as f64 / src.0 as f64).min(dst.1 as f64 / src.1 as f64);
    let size = |s: u32, d: u32| {
        let v = (s as f64 * k).round() as u32;
        if v + 4 >= d { d } else { v & !1 }
    };
    let (w, h) = (size(src.0, dst.0), size(src.1, dst.1));
    let (x, y) = ((dst.0 - w) / 2 & !1, (dst.1 - h) / 2 & !1);
    RECT { left: x as i32, top: y as i32, right: (x + w) as i32, bottom: (y + h) as i32 }
}

pub struct Device {
    pub d3d: ID3D11Device,
    pub ctx: ID3D11DeviceContext,
    pub manager: IMFDXGIDeviceManager,
    video: ID3D11VideoDevice,
    proc_ctx: ID3D11VideoContext,
}

impl Device {
    pub unsafe fn new() -> Result<Self> {
        let mut device = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )?;
        Self::bind(require(device)?)
    }
    // 采集和回看共用受多线程保护的显卡设备，各自使用独立的媒体管理器。
    pub unsafe fn bind(d3d: ID3D11Device) -> Result<Self> {
        let ctx = d3d.GetImmediateContext()?;
        let mt: ID3D11Multithread = ctx.cast()?;
        let _ = mt.SetMultithreadProtected(true);
        let (mut token, mut manager) = (0, None);
        MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
        let manager = require(manager)?;
        manager.ResetDevice(&d3d, token)?;
        let video = d3d.cast()?;
        let proc_ctx = ctx.cast()?;
        Ok(Self { d3d, ctx, manager, video, proc_ctx })
    }
    pub unsafe fn capture_device(&self) -> Result<IDirect3DDevice> {
        let dx: IDXGIDevice = self.d3d.cast()?;
        CreateDirect3D11DeviceFromDXGIDevice(&dx)?.cast()
    }
    pub unsafe fn processor(
        &self,
        src: (u32, u32),
        dst: (u32, u32),
        fps: u32,
        encoding: bool,
    ) -> Result<Processor> {
        let rate = DXGI_RATIONAL { Numerator: fps, Denominator: 1 };
        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: src.0,
            InputHeight: src.1,
            OutputFrameRate: rate,
            OutputWidth: dst.0,
            OutputHeight: dst.1,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };
        let formats = self.video.CreateVideoProcessorEnumerator(&desc)?;
        let proc = self.video.CreateVideoProcessor(&formats, 0)?;
        let rect = |(w, h): (u32, u32)| RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 };
        let c = &self.proc_ctx;
        c.VideoProcessorSetStreamFrameFormat(&proc, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
        c.VideoProcessorSetStreamAutoProcessingMode(&proc, 0, false);
        c.VideoProcessorSetStreamSourceRect(&proc, 0, true, Some(&rect(src)));
        c.VideoProcessorSetStreamDestRect(&proc, 0, true, Some(&fit(src, dst)));
        let black = D3D11_VIDEO_COLOR {
            Anonymous: D3D11_VIDEO_COLOR_0 { RGBA: D3D11_VIDEO_COLOR_RGBA { R: 0., G: 0., B: 0., A: 1. } },
        };
        c.VideoProcessorSetOutputBackgroundColor(&proc, false, &black);
        // 第 2 位选择 BT.709，第 4 至 5 位指定全范围 RGB 与视频范围 NV12。
        let cs =
            |full: bool| D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 4 | if full { 2 << 4 } else { 1 << 4 } };
        c.VideoProcessorSetStreamColorSpace(&proc, 0, &cs(encoding));
        c.VideoProcessorSetOutputColorSpace(&proc, &cs(!encoding));
        Ok(Processor { formats, proc })
    }

    pub unsafe fn output_view(
        &self,
        p: &Processor,
        tex: &ID3D11Texture2D,
    ) -> Result<ID3D11VideoProcessorOutputView> {
        let desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        let mut view = None;
        self.video.CreateVideoProcessorOutputView(tex, &p.formats, &desc, Some(&mut view))?;
        require(view)
    }

    pub unsafe fn surface(&self, p: &Processor, w: u32, h: u32) -> Result<Surface> {
        let mut desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            ArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_VIDEO_ENCODER.0) as u32,
            ..Default::default()
        };
        let mut tex = None;
        if self.d3d.CreateTexture2D(&desc, None, Some(&mut tex)).is_err() {
            desc.BindFlags = D3D11_BIND_RENDER_TARGET.0 as u32;
            self.d3d.CreateTexture2D(&desc, None, Some(&mut tex))?;
        }
        let tex = require(tex)?;
        let view = self.output_view(p, &tex)?;
        Ok(Surface { tex, view, len: w * h * 3 / 2 })
    }

    pub unsafe fn convert(
        &self,
        p: &Processor,
        src: &ID3D11Texture2D,
        slice: u32,
        dst: &ID3D11VideoProcessorOutputView,
    ) -> Result<()> {
        let input = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            FourCC: 0,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: slice },
            },
        };
        let mut view = None;
        self.video.CreateVideoProcessorInputView(src, &p.formats, &input, Some(&mut view))?;
        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: ManuallyDrop::new(view),
            ..Default::default()
        };
        let hr = self.proc_ctx.VideoProcessorBlt(&p.proc, dst, 0, std::slice::from_ref(&stream));
        ManuallyDrop::drop(&mut stream.pInputSurface);
        hr
    }
}

pub struct Processor {
    formats: ID3D11VideoProcessorEnumerator,
    proc: ID3D11VideoProcessor,
}
pub struct Surface {
    tex: ID3D11Texture2D,
    pub view: ID3D11VideoProcessorOutputView,
    len: u32,
}
impl Surface {
    pub unsafe fn sample(&self, t: i64, duration: i64) -> Result<IMFSample> {
        let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &self.tex, 0, false)?;
        buffer.SetCurrentLength(self.len)?;
        let sample = MFCreateSample()?;
        sample.AddBuffer(&buffer)?;
        sample.SetSampleTime(t)?;
        sample.SetSampleDuration(duration)?;
        Ok(sample)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn other_shapes_are_centred_without_stretching() {
        let at = |s, d| {
            let r = fit(s, d);
            (r.left, r.top, r.right, r.bottom)
        };
        assert_eq!(at((3840, 2160), (1920, 1080)), (0, 0, 1920, 1080));
        assert_eq!(at((2560, 1600), (1728, 1080)), (0, 0, 1728, 1080));
        assert_eq!(at((1024, 768), (1920, 1080)), (240, 0, 1680, 1080));
        assert_eq!(at((1920, 1080), (1728, 1080)), (0, 54, 1728, 1026));
    }
}

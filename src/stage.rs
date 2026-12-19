use crate::gpu::require;
use std::{io::Cursor, mem::size_of};
use windows::{
    core::{Interface, Result},
    Win32::{
        Foundation::HWND,
        Graphics::{
            Direct3D::*,
            Direct3D11::*,
            DirectComposition::*,
            Dxgi::{Common::*, *},
        },
    },
};

// 与 portal.hlsl 中的 Scene 逐字段对应。
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Scene {
    pub size: [f32; 2],
    pub scale: f32,
    pub time: f32,
    pub video: [f32; 4],
    pub radius: f32,
    pub morph: f32,
    pub fire: f32,
    pub spell: f32,
    pub spin: [f32; 3],
    pub speed: f32,
    pub blend: f32,
    pub bloom: f32,
    pub shade: f32,
    pub rest: f32,
}

pub struct Picture {
    pub tex: ID3D11Texture2D,
    pub srv: ID3D11ShaderResourceView,
}
impl Picture {
    pub unsafe fn new(d3d: &ID3D11Device, w: u32, h: u32) -> Result<Self> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            ArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as _,
            ..Default::default()
        };
        let mut tex = None;
        d3d.CreateTexture2D(&desc, None, Some(&mut tex))?;
        Self::view(d3d, require(tex)?)
    }
    unsafe fn view(d3d: &ID3D11Device, tex: ID3D11Texture2D) -> Result<Self> {
        let mut srv = None;
        d3d.CreateShaderResourceView(&tex, None, Some(&mut srv))?;
        Ok(Self { tex, srv: require(srv)? })
    }
    unsafe fn light(d3d: &ID3D11Device, webp: &[u8]) -> Result<Self> {
        let (edge, data) = decode_light(webp);
        let desc = D3D11_TEXTURE2D_DESC {
            Width: edge,
            Height: edge,
            ArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_IMMUTABLE,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as _,
            ..Default::default()
        };
        let init = D3D11_SUBRESOURCE_DATA { pSysMem: data.as_ptr().cast(), SysMemPitch: edge, SysMemSlicePitch: 0 };
        let mut tex = None;
        d3d.CreateTexture2D(&desc, Some(&init), Some(&mut tex))?;
        Self::view(d3d, require(tex)?)
    }
}

pub const LIGHTS: [&[u8]; 3] = [
    include_bytes!("../assets/ring.webp"),
    include_bytes!("../assets/star.webp"),
    include_bytes!("../assets/rune.webp"),
];
// 法阵素材是灰度强度图，随程序内置，解码失败只可能是构建错误。
// 不透明的正方形图片，返回边长和 RGB 数据。
pub fn decode_rgb(webp: &[u8]) -> (u32, Vec<u8>) {
    let mut d = image_webp::WebPDecoder::new(Cursor::new(webp)).expect("图片素材");
    let (w, h) = d.dimensions();
    assert!(w == h && !d.has_alpha());
    let mut raw = vec![0; w as usize * h as usize * 3];
    d.read_image(&mut raw).expect("图片素材");
    (w, raw)
}
pub fn decode_light(webp: &[u8]) -> (u32, Vec<u8>) {
    let mut d = image_webp::WebPDecoder::new(Cursor::new(webp)).expect("法阵素材");
    let (w, h) = d.dimensions();
    let n = if d.has_alpha() { 4 } else { 3 };
    let mut raw = vec![0; w as usize * h as usize * n];
    d.read_image(&mut raw).expect("法阵素材");
    (w, raw.chunks_exact(n).map(|p| p[1]).collect())
}

// 一张覆盖传送门及其火花范围的透明画布，由 DirectComposition 合成到桌面。
pub struct Stage {
    ctx: ID3D11DeviceContext,
    d3d: ID3D11Device,
    swap: IDXGISwapChain1,
    _comp: IDCompositionDevice,
    _target: IDCompositionTarget,
    _visual: IDCompositionVisual,
    rtv: Option<ID3D11RenderTargetView>,
    full: ID3D11VertexShader,
    portal: ID3D11PixelShader,
    spark: ID3D11VertexShader,
    ember: ID3D11PixelShader,
    buffer: ID3D11Buffer,
    sampler: ID3D11SamplerState,
    add: ID3D11BlendState,
    raster: ID3D11RasterizerState,
    lights: Vec<Picture>,
    size: (u32, u32),
}

impl Stage {
    pub unsafe fn new(hwnd: isize, d3d: &ID3D11Device, w: u32, h: u32) -> Result<Self> {
        let dx: IDXGIDevice = d3d.cast()?;
        let factory: IDXGIFactory2 = dx.GetAdapter()?.GetParent()?;
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: w,
            Height: h,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            ..Default::default()
        };
        let swap = factory.CreateSwapChainForComposition(d3d, &desc, None)?;
        let comp: IDCompositionDevice = DCompositionCreateDevice(&dx)?;
        let target = comp.CreateTargetForHwnd(HWND(hwnd as _), true)?;
        let visual = comp.CreateVisual()?;
        visual.SetContent(&swap)?;
        target.SetRoot(&visual)?;
        comp.Commit()?;

        let (mut full, mut portal, mut spark, mut ember) = (None, None, None, None);
        d3d.CreateVertexShader(include_bytes!(concat!(env!("OUT_DIR"), "/vs_full.cso")), None, Some(&mut full))?;
        d3d.CreatePixelShader(include_bytes!(concat!(env!("OUT_DIR"), "/ps_portal.cso")), None, Some(&mut portal))?;
        d3d.CreateVertexShader(include_bytes!(concat!(env!("OUT_DIR"), "/vs_spark.cso")), None, Some(&mut spark))?;
        d3d.CreatePixelShader(include_bytes!(concat!(env!("OUT_DIR"), "/ps_spark.cso")), None, Some(&mut ember))?;
        let mut buffer = None;
        let desc = D3D11_BUFFER_DESC {
            ByteWidth: size_of::<Scene>() as _,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as _,
            ..Default::default()
        };
        d3d.CreateBuffer(&desc, None, Some(&mut buffer))?;
        let mut sampler = None;
        let desc = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
            MaxLOD: f32::MAX,
            ..Default::default()
        };
        d3d.CreateSamplerState(&desc, Some(&mut sampler))?;
        let mut blend = D3D11_BLEND_DESC::default();
        blend.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
            BlendEnable: true.into(),
            SrcBlend: D3D11_BLEND_ONE,
            DestBlend: D3D11_BLEND_ONE,
            BlendOp: D3D11_BLEND_OP_ADD,
            SrcBlendAlpha: D3D11_BLEND_ONE,
            DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
            BlendOpAlpha: D3D11_BLEND_OP_ADD,
            RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as _,
        };
        let mut add = None;
        d3d.CreateBlendState(&blend, Some(&mut add))?;
        let mut raster = None;
        let desc = D3D11_RASTERIZER_DESC {
            FillMode: D3D11_FILL_SOLID,
            CullMode: D3D11_CULL_NONE,
            DepthClipEnable: true.into(),
            ..Default::default()
        };
        d3d.CreateRasterizerState(&desc, Some(&mut raster))?;
        let lights = LIGHTS.iter().map(|l| Picture::light(d3d, l)).collect::<Result<_>>()?;
        Ok(Self {
            ctx: d3d.GetImmediateContext()?,
            d3d: d3d.clone(),
            swap,
            _comp: comp,
            _target: target,
            _visual: visual,
            rtv: None,
            full: require(full)?,
            portal: require(portal)?,
            spark: require(spark)?,
            ember: require(ember)?,
            buffer: require(buffer)?,
            sampler: require(sampler)?,
            add: require(add)?,
            raster: require(raster)?,
            lights,
            size: (w, h),
        })
    }
    pub unsafe fn resize(&mut self, w: u32, h: u32) -> Result<()> {
        if self.size != (w, h) {
            self.rtv = None;
            self.ctx.OMSetRenderTargets(None, None);
            self.swap.ResizeBuffers(0, w, h, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))?;
            self.size = (w, h);
        }
        Ok(())
    }
    pub unsafe fn draw(&mut self, scene: &Scene, sharp: &Picture, pair: Option<(&Picture, &Picture)>) -> Result<()> {
        if self.rtv.is_none() {
            let back: ID3D11Texture2D = self.swap.GetBuffer(0)?;
            self.d3d.CreateRenderTargetView(&back, None, Some(&mut self.rtv))?;
        }
        let c = &self.ctx;
        c.UpdateSubresource(&self.buffer, 0, None, (scene as *const Scene).cast(), 0, 0);
        c.OMSetRenderTargets(Some(std::slice::from_ref(&self.rtv)), None);
        let view = D3D11_VIEWPORT { Width: self.size.0 as f32, Height: self.size.1 as f32, MaxDepth: 1., ..Default::default() };
        c.RSSetViewports(Some(&[view]));
        c.RSSetState(&self.raster);
        c.IASetInputLayout(None);
        let cb = [Some(self.buffer.clone())];
        c.VSSetConstantBuffers(0, Some(&cb));
        c.PSSetConstantBuffers(0, Some(&cb));
        c.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
        let (a, b) = pair.unwrap_or((sharp, sharp));
        let mut views = vec![Some(sharp.srv.clone()), Some(a.srv.clone()), Some(b.srv.clone())];
        views.extend(self.lights.iter().map(|l| Some(l.srv.clone())));
        c.PSSetShaderResources(0, Some(&views));
        c.OMSetBlendState(None, None, u32::MAX);
        c.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        c.VSSetShader(&self.full, None);
        c.PSSetShader(&self.portal, None);
        c.Draw(3, 0);
        if scene.fire > 0.01 {
            c.OMSetBlendState(&self.add, None, u32::MAX);
            c.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            c.VSSetShader(&self.spark, None);
            c.PSSetShader(&self.ember, None);
            c.DrawInstanced(4, 2600, 0, 0);
        }
        // 视频处理器还要写入这些纹理，用完立即解绑。
        c.PSSetShaderResources(0, Some(&vec![None; views.len()]));
        #[cfg(test)]
        {
            // 翻转后的缓冲不可读，测试用例在提交前取图。
            Ok(())
        }
        #[cfg(not(test))]
        self.swap.Present(0, DXGI_PRESENT(0)).ok()
    }
    // 测试时取回当前画面，保存为 BMP（合成到指定底色上）。
    #[cfg(test)]
    pub unsafe fn grab(&self, path: &str) {
        let back: ID3D11Texture2D = self.swap.GetBuffer(0).unwrap();
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        back.GetDesc(&mut desc);
        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.MiscFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as _;
        let mut copy = None;
        self.d3d.CreateTexture2D(&desc, None, Some(&mut copy)).unwrap();
        let copy = copy.unwrap();
        self.ctx.CopyResource(&copy, &back);
        let mut map = D3D11_MAPPED_SUBRESOURCE::default();
        self.ctx.Map(&copy, 0, D3D11_MAP_READ, 0, Some(&mut map)).unwrap();
        let (w, h) = (desc.Width as usize, desc.Height as usize);
        let mut out = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            out.extend_from_slice(std::slice::from_raw_parts(map.pData.cast::<u8>().add(y * map.RowPitch as usize), w * 4));
        }
        self.ctx.Unmap(&copy, 0);
        std::fs::write(path, crate::paint::bmp(w as i32, h as i32, &out)).unwrap();
    }
}

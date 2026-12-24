// 用显卡绘制宝石与时间盘。绘制代码与 GDI+ 版本共用，这里只负责把图形收集起来一次画完。
use crate::{
    gpu::require,
    paint::{Canvas, Jewel, Sigil, TURN},
    win::{Ui, Window, OVERLAY, REVIEW},
};
use std::{cell::RefCell, collections::HashMap, mem::size_of};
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
use windows_sys::Win32::{Foundation::RECT, UI::WindowsAndMessaging::*};

// 与 skin.hlsl 中的 Item 逐字段对应。
#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq)]
struct Item {
    axes: [f32; 4],
    at: [f32; 2],
    size: [f32; 2],
    uv: [f32; 4],
    color: [f32; 4],
    kind: f32,
    radius: f32,
    width: f32,
    slice: f32,
}
#[derive(Clone, PartialEq, Eq, Hash)]
struct Word {
    text: String,
    px: u32,
    scale: u32,
    bold: bool,
}
pub struct Batch {
    items: Vec<Item>,
    words: Vec<(usize, Word)>,
    // 局部坐标到像素的变换：两根轴与原点。
    axes: [f32; 4],
    origin: [f32; 2],
    scale: f32,
}
fn rgba(c: u32) -> [f32; 4] {
    [c >> 16, c >> 8, c, c >> 24].map(|v| (v & 255) as f32 / 255.)
}
impl Batch {
    fn new(origin: (f32, f32), scale: f32) -> RefCell<Self> {
        let axes = [scale, 0., 0., scale];
        RefCell::new(Self { items: Vec::new(), words: Vec::new(), axes, origin: [origin.0, origin.1], scale })
    }
    fn place(&self, x: f32, y: f32) -> [f32; 2] {
        let a = self.axes;
        [self.origin[0] + a[0] * x + a[2] * y, self.origin[1] + a[1] * x + a[3] * y]
    }
    fn push(&mut self, x: f32, y: f32, item: Item) {
        if item.color[3] > 0. {
            self.items.push(Item { axes: self.axes, at: self.place(x, y), ..item });
        }
    }
    pub fn line(&mut self, x: f32, y: f32, u: f32, v: f32, width: f32, col: u32) {
        let (dx, dy) = (u - x, v - y);
        let length = dx.hypot(dy);
        let (c, s) = if length > 1e-4 { (dx / length, dy / length) } else { (1., 0.) };
        let a = self.axes;
        let turned = [a[0] * c + a[2] * s, a[1] * c + a[3] * s, a[2] * c - a[0] * s, a[3] * c - a[1] * s];
        let at = self.place((x + u) * 0.5, (y + v) * 0.5);
        // 线宽以屏幕像素计，与 GDI+ 版本相同，不随缩放变粗。
        let r = width * 0.5 / self.scale;
        self.items.push(Item { axes: turned, at, size: [length * 0.5 + r, r], radius: r, color: rgba(col), ..Default::default() });
    }
    // 圆角矩形，width 为 0 时填充。
    pub fn round(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, width: f32, col: u32) {
        let (a, b) = (w * 0.5, h * 0.5);
        self.push(x + a, y + b, Item { size: [a, b], radius: r.min(a).min(b), width: width / self.scale, color: rgba(col), ..Default::default() });
    }
    pub fn glow(&mut self, x: f32, y: f32, r: f32, col: u32) {
        self.push(x, y, Item { size: [r, r], kind: 1., color: rgba(col), ..Default::default() });
    }
    pub fn gem(&mut self, index: usize, lit: bool, x: f32, y: f32, r: f32) {
        let item = Item { size: [r, r], kind: 3., color: [1.; 4], width: lit as u8 as f32, slice: index as f32, ..Default::default() };
        self.push(x, y, item);
    }
    pub fn sigil(&mut self, r: f32, spin: [f32; 3], gain: f32) {
        let uv = [spin[0], spin[1], spin[2], 0.];
        self.push(0., 0., Item { size: [r, r], kind: 4., uv, color: [1., 1., 1., gain], ..Default::default() });
    }
    pub fn text(&mut self, s: &str, x: f32, y: f32, px: f32, col: u32, bold: bool) {
        if col >> 24 == 0 || s.is_empty() {
            return;
        }
        let word = Word { text: s.into(), px: px.to_bits(), scale: self.scale.to_bits(), bold };
        self.words.push((self.items.len(), word));
        let axes = [1., 0., 0., 1.];
        self.items.push(Item { axes, at: self.place(x, y), kind: 2., color: rgba(col), ..Default::default() });
    }
    // 以 (x, y) 为原点旋转并缩放，返回原来的变换供恢复。
    pub fn turn(&mut self, x: f32, y: f32, degrees: f32, sx: f32, sy: f32) -> ([f32; 4], [f32; 2]) {
        let old = (self.axes, self.origin);
        let (s, c) = degrees.to_radians().sin_cos();
        let a = self.axes;
        self.origin = self.place(x, y);
        self.axes = [
            (a[0] * c + a[2] * s) * sx,
            (a[1] * c + a[3] * s) * sx,
            (a[2] * c - a[0] * s) * sy,
            (a[3] * c - a[1] * s) * sy,
        ];
        old
    }
    pub fn restore(&mut self, old: ([f32; 4], [f32; 2])) {
        (self.axes, self.origin) = old;
    }
}

const ATLAS: u32 = 1024;
const MOST: usize = 1024;
// 文字贴图：每段文字只用 GDI+ 画一次。
#[derive(Default)]
struct Shelf {
    known: HashMap<Word, ([f32; 4], [f32; 2])>,
    x: u32,
    y: u32,
    row: u32,
}

pub struct Skin {
    ctx: ID3D11DeviceContext,
    d3d: ID3D11Device,
    swap: IDXGISwapChain1,
    _comp: IDCompositionDevice,
    _target: IDCompositionTarget,
    _visual: IDCompositionVisual,
    rtv: Option<ID3D11RenderTargetView>,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    items: ID3D11Buffer,
    view: ID3D11Buffer,
    blend: ID3D11BlendState,
    raster: ID3D11RasterizerState,
    sampler: ID3D11SamplerState,
    gems: ID3D11Texture2D,
    atlas: ID3D11Texture2D,
    srvs: [Option<ID3D11ShaderResourceView>; 4],
    loaded: [bool; TURN],
    levels: u32,
    shelf: Shelf,
    size: (u32, u32),
    last: (Vec<Item>, f32),
    pub window: Window,
}

unsafe fn texture(d3d: &ID3D11Device, desc: D3D11_TEXTURE2D_DESC, data: Option<&[Vec<u8>]>) -> Result<ID3D11Texture2D> {
    let init: Vec<_> = data
        .unwrap_or_default()
        .iter()
        .map(|d| D3D11_SUBRESOURCE_DATA { pSysMem: d.as_ptr().cast(), SysMemPitch: desc.Width, SysMemSlicePitch: 0 })
        .collect();
    let mut tex = None;
    d3d.CreateTexture2D(&desc, (!init.is_empty()).then_some(init.as_ptr()), Some(&mut tex))?;
    require(tex)
}

impl Skin {
    pub unsafe fn new(owner: windows_sys::Win32::Foundation::HWND, d3d: &ID3D11Device, w: u32, h: u32) -> Ui<Self> {
        let style = OVERLAY | WS_EX_TRANSPARENT | WS_EX_NOREDIRECTIONBITMAP;
        let window = Window::new(REVIEW, style, WS_POPUP, owner, RECT { right: w as i32, bottom: h as i32, ..Default::default() })?;
        SetLayeredWindowAttributes(window.0, 0, 255, LWA_ALPHA);
        Self::build(window, d3d, w, h).map_err(|e| e.message())
    }
    unsafe fn build(window: Window, d3d: &ID3D11Device, w: u32, h: u32) -> Result<Self> {
        let dx: IDXGIDevice = d3d.cast()?;
        let factory: IDXGIFactory2 = dx.GetAdapter()?.GetParent()?;
        let one = DXGI_SAMPLE_DESC { Count: 1, Quality: 0 };
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: w,
            Height: h,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: one,
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            ..Default::default()
        };
        let swap = factory.CreateSwapChainForComposition(d3d, &desc, None)?;
        let comp: IDCompositionDevice = DCompositionCreateDevice(&dx)?;
        let target = comp.CreateTargetForHwnd(HWND(window.0 as _), true)?;
        let visual = comp.CreateVisual()?;
        visual.SetContent(&swap)?;
        target.SetRoot(&visual)?;
        comp.Commit()?;
        let (mut vs, mut ps) = (None, None);
        d3d.CreateVertexShader(include_bytes!(concat!(env!("OUT_DIR"), "/vs_skin.cso")), None, Some(&mut vs))?;
        d3d.CreatePixelShader(include_bytes!(concat!(env!("OUT_DIR"), "/ps_skin.cso")), None, Some(&mut ps))?;
        let stride = size_of::<Item>() as u32;
        let (mut items, mut view) = (None, None);
        let desc = D3D11_BUFFER_DESC {
            ByteWidth: stride * MOST as u32,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as _,
            Usage: D3D11_USAGE_DYNAMIC,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as _,
            MiscFlags: D3D11_RESOURCE_MISC_BUFFER_STRUCTURED.0 as _,
            StructureByteStride: stride,
        };
        d3d.CreateBuffer(&desc, None, Some(&mut items))?;
        let desc = D3D11_BUFFER_DESC { ByteWidth: 16, BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as _, ..Default::default() };
        d3d.CreateBuffer(&desc, None, Some(&mut view))?;
        let mut state = D3D11_BLEND_DESC::default();
        state.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
            BlendEnable: true.into(),
            SrcBlend: D3D11_BLEND_ONE,
            DestBlend: D3D11_BLEND_INV_SRC1_COLOR,
            BlendOp: D3D11_BLEND_OP_ADD,
            SrcBlendAlpha: D3D11_BLEND_ONE,
            DestBlendAlpha: D3D11_BLEND_INV_SRC1_ALPHA,
            BlendOpAlpha: D3D11_BLEND_OP_ADD,
            RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as _,
        };
        let (mut blend, mut raster, mut sampler) = (None, None, None);
        d3d.CreateBlendState(&state, Some(&mut blend))?;
        let desc = D3D11_RASTERIZER_DESC { FillMode: D3D11_FILL_SOLID, CullMode: D3D11_CULL_NONE, DepthClipEnable: true.into(), ..Default::default() };
        d3d.CreateRasterizerState(&desc, Some(&mut raster))?;
        let desc = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
            MaxLOD: f32::MAX,
            ..Default::default()
        };
        d3d.CreateSamplerState(&desc, Some(&mut sampler))?;
        let edge = Jewel::edge();
        let levels = 5;
        let desc = D3D11_TEXTURE2D_DESC {
            Width: edge,
            Height: edge,
            ArraySize: TURN as u32,
            MipLevels: levels,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: one,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as _,
            MiscFlags: D3D11_RESOURCE_MISC_GENERATE_MIPS.0 as _,
            ..Default::default()
        };
        let gems = texture(d3d, desc, None)?;
        let grey = D3D11_TEXTURE2D_DESC {
            Width: ATLAS,
            Height: ATLAS / 2,
            ArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8_UNORM,
            SampleDesc: one,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as _,
            ..Default::default()
        };
        let atlas = texture(d3d, grey, None)?;
        let (edge, layers) = Sigil::maps();
        let desc = D3D11_TEXTURE2D_DESC { Width: edge, Height: edge, ArraySize: layers.len() as u32, ..grey };
        let lights = texture(d3d, desc, Some(&layers))?;
        let items = require(items)?;
        let mut srvs = [None, None, None, None];
        d3d.CreateShaderResourceView(&items, None, Some(&mut srvs[0]))?;
        d3d.CreateShaderResourceView(&gems, None, Some(&mut srvs[1]))?;
        d3d.CreateShaderResourceView(&atlas, None, Some(&mut srvs[2]))?;
        d3d.CreateShaderResourceView(&lights, None, Some(&mut srvs[3]))?;
        Ok(Self {
            ctx: d3d.GetImmediateContext()?,
            d3d: d3d.clone(),
            swap,
            _comp: comp,
            _target: target,
            _visual: visual,
            rtv: None,
            vs: require(vs)?,
            ps: require(ps)?,
            items,
            view: require(view)?,
            blend: require(blend)?,
            raster: require(raster)?,
            sampler: require(sampler)?,
            gems,
            atlas,
            srvs,
            loaded: [false; TURN],
            levels,
            shelf: Shelf::default(),
            size: (w, h),
            last: (Vec::new(), -1.),
            window,
        })
    }
    pub unsafe fn resize(&mut self, w: u32, h: u32) -> Result<()> {
        if self.size != (w, h) {
            self.rtv = None;
            self.ctx.OMSetRenderTargets(None, None);
            self.swap.ResizeBuffers(0, w, h, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))?;
            self.size = (w, h);
            self.last.1 = -1.;
        }
        Ok(())
    }
    unsafe fn load_gem(&mut self, index: usize) -> Result<()> {
        let Some((edge, pixels)) = Jewel::pixels(index) else { return Ok(()) };
        let slot = index as u32 * self.levels;
        self.ctx.UpdateSubresource(&self.gems, slot, None, pixels.as_ptr().cast(), edge * 4, 0);
        let desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            ViewDimension: D3D_SRV_DIMENSION_TEXTURE2DARRAY,
            Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2DArray: D3D11_TEX2D_ARRAY_SRV {
                    MostDetailedMip: 0,
                    MipLevels: self.levels,
                    FirstArraySlice: index as u32,
                    ArraySize: 1,
                },
            },
        };
        let mut one = None;
        self.d3d.CreateShaderResourceView(&self.gems, Some(&desc), Some(&mut one))?;
        self.ctx.GenerateMips(&require(one)?);
        self.loaded[index] = true;
        Ok(())
    }
    // 返回文字在贴图中的范围与像素尺寸。
    unsafe fn word(&mut self, word: &Word) -> Option<([f32; 4], [f32; 2])> {
        if let Some(found) = self.shelf.known.get(word) {
            return Some(*found);
        }
        let (px, scale) = (f32::from_bits(word.px), f32::from_bits(word.scale));
        let wide: f32 = word.text.chars().map(|c| if c.is_ascii() { 0.68 } else { 1.06 }).sum();
        let w = ((wide * px + 8.) * scale).ceil().min(ATLAS as f32) as u32;
        let h = (px * 1.9 * scale).ceil() as u32;
        if self.shelf.x + w > ATLAS {
            (self.shelf.x, self.shelf.y, self.shelf.row) = (0, self.shelf.y + self.shelf.row + 1, 0);
        }
        if self.shelf.y + h > ATLAS / 2 {
            return None;
        }
        let mut c = Canvas::default();
        let middle = (w as f32 * 0.5, h as f32 * 0.5);
        c.paint(w as i32, h as i32, middle, scale, |p| p.text(&word.text, 0., 0., px, 0xffff_ffff, word.bold));
        let mask: Vec<u8> = c.pixels().chunks_exact(4).map(|p| p[3]).collect();
        if mask.len() != (w * h) as usize {
            return None;
        }
        let (x, y) = (self.shelf.x, self.shelf.y);
        let area = D3D11_BOX { left: x, top: y, front: 0, right: x + w, bottom: y + h, back: 1 };
        self.ctx.UpdateSubresource(&self.atlas, 0, Some(&area), mask.as_ptr().cast(), w, 0);
        self.shelf.x += w + 1;
        self.shelf.row = self.shelf.row.max(h);
        let (u, v) = (ATLAS as f32, (ATLAS / 2) as f32);
        let uv = [x as f32 / u, y as f32 / v, (x + w) as f32 / u, (y + h) as f32 / v];
        let found = (uv, [w as f32, h as f32]);
        self.shelf.known.insert(word.clone(), found);
        Some(found)
    }
    // 画面没有变化时不提交。
    pub unsafe fn draw(&mut self, origin: (f32, f32), scale: f32, fade: f32, paint: impl FnOnce(&crate::paint::Painter)) -> Result<()> {
        let batch = Batch::new(origin, scale);
        paint(&crate::paint::Painter::on(&batch));
        let mut batch = batch.into_inner();
        // 贴图快满时整张重来。
        if self.shelf.y > ATLAS / 4 {
            self.shelf = Shelf::default();
        }
        for (i, word) in std::mem::take(&mut batch.words) {
            let item = &mut batch.items[i];
            match self.word(&word) {
                Some((uv, [w, h])) => {
                    // 对齐到整像素，文字才清晰。
                    let snap = |c: f32, n: f32| (c - n * 0.5).round() + n * 0.5;
                    (item.uv, item.size) = (uv, [w * 0.5, h * 0.5]);
                    item.at = [snap(item.at[0], w), snap(item.at[1], h)];
                }
                None => item.color[3] = 0.,
            }
        }
        batch.items.truncate(MOST);
        if self.last.1 == fade && self.last.0 == batch.items {
            return Ok(());
        }
        for i in 0..batch.items.len() {
            let item = batch.items[i];
            if item.kind == 3. && !self.loaded[item.slice as usize % TURN] {
                self.load_gem(item.slice as usize % TURN)?;
            }
        }
        if self.rtv.is_none() {
            let back: ID3D11Texture2D = self.swap.GetBuffer(0)?;
            self.d3d.CreateRenderTargetView(&back, None, Some(&mut self.rtv))?;
        }
        let c = &self.ctx;
        let mut map = D3D11_MAPPED_SUBRESOURCE::default();
        c.Map(&self.items, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut map))?;
        std::ptr::copy_nonoverlapping(batch.items.as_ptr(), map.pData.cast(), batch.items.len());
        c.Unmap(&self.items, 0);
        let (w, h) = (self.size.0 as f32, self.size.1 as f32);
        c.UpdateSubresource(&self.view, 0, None, [w, h, fade, 0f32].as_ptr().cast(), 0, 0);
        c.ClearRenderTargetView(self.rtv.as_ref().unwrap(), &[0.; 4]);
        c.OMSetRenderTargets(Some(std::slice::from_ref(&self.rtv)), None);
        c.RSSetViewports(Some(&[D3D11_VIEWPORT { Width: w, Height: h, MaxDepth: 1., ..Default::default() }]));
        c.RSSetState(&self.raster);
        c.OMSetBlendState(&self.blend, None, u32::MAX);
        c.IASetInputLayout(None);
        c.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
        c.VSSetShader(&self.vs, None);
        c.PSSetShader(&self.ps, None);
        let view = [Some(self.view.clone())];
        c.VSSetConstantBuffers(0, Some(&view));
        c.PSSetConstantBuffers(0, Some(&view));
        c.VSSetShaderResources(0, Some(&self.srvs[..1]));
        c.PSSetShaderResources(0, Some(&self.srvs));
        c.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
        c.DrawInstanced(4, batch.items.len() as u32, 0, 0);
        c.VSSetShaderResources(0, Some(&[None]));
        c.PSSetShaderResources(0, Some(&[None, None, None, None]));
        c.OMSetRenderTargets(None, None);
        self.last = (batch.items, fade);
        #[cfg(test)]
        return Ok(());
        #[cfg(not(test))]
        self.swap.Present(0, DXGI_PRESENT(0)).ok()
    }
    // 放到指定位置，不改变前后顺序。
    pub unsafe fn place(&self, x: i32, y: i32) {
        let mut r = RECT::default();
        GetWindowRect(self.window.0, &mut r);
        let (w, h) = (self.size.0 as i32, self.size.1 as i32);
        if (r.left, r.top, r.right - r.left, r.bottom - r.top) != (x, y, w, h) {
            SetWindowPos(self.window.0, std::ptr::null_mut(), x, y, w, h, SWP_NOACTIVATE | SWP_NOZORDER);
        }
    }
    #[cfg(test)]
    unsafe fn grab(&self, path: &str) {
        let back: ID3D11Texture2D = self.swap.GetBuffer(0).unwrap();
        let shot = crate::play::download(&self.d3d, &self.ctx, &back, self.size).unwrap();
        std::fs::write(path, crate::paint::bmp(shot.width as i32, shot.height as i32, &shot.data)).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{art::*, gpu::Device, paint::Engine, video::{now, SECOND}};
    use windows_sys::Win32::UI::WindowsAndMessaging::DefWindowProcW;

    // 用显卡画出各状态的预览图并测速：cargo test skin -- --ignored
    #[test]
    #[ignore]
    fn preview_and_speed() {
        let dir = std::env::var("TIMEGEM_PREVIEW").unwrap();
        unsafe {
            let _engine = Engine::new().unwrap();
            let _ = crate::win::register(Some(DefWindowProcW));
            let g = Device::new().unwrap();
            for scale in [1f32, 2.] {
                let (w, h) = STAGE;
                let size = |v: f32| (v * scale).ceil() as u32;
                let mut skin = Skin::new(std::ptr::null_mut(), &g.d3d, size(w), size(h)).unwrap();
                let mut kit = Kit::default();
                let at = (w * 0.5 * scale, OPEN_EXTENT.1 * scale);
                let mut d = Dial { active: true, available: 47 * SECOND, hovered: true, spin: 2., ..Default::default() };
                let mut shot = |skin: &mut Skin, d: &Dial, name: &str| {
                    skin.draw(at, scale, 1., |p| charm_on(p, &mut kit, d)).unwrap();
                    skin.grab(&format!("{dir}/gpu{scale}_{name}.bmp"));
                };
                shot(&mut skin, &d, "orb");
                d.active = false;
                shot(&mut skin, &d, "off");
                (d.active, d.hot, d.open) = (true, 10, 1.);
                shot(&mut skin, &d, "dial");
                (d.open, d.edge, d.hovered) = (0., (SNAP, 0.), false);
                for tuck in [0.4, 0.62, 1.] {
                    (d.tuck, d.time) = (tuck, 3. + tuck);
                    shot(&mut skin, &d, &format!("tuck{tuck}"));
                }
                for (name, open, hz) in [("宝石", 0., 12.5), ("时间盘", 1., 60.)] {
                    let mut d = Dial { active: true, available: 47 * SECOND, open, ..Default::default() };
                    // 先转一圈，把宝石的各个角度都载入。
                    for i in 0..300 {
                        if i == 150 {
                            g.ctx.Flush();
                        }
                        d.spin = i as f32 * 0.08;
                        skin.draw(at, scale, 1., |p| charm_on(p, &mut kit, &d)).unwrap();
                    }
                    let t = now();
                    for _ in 0..300 {
                        d.spin += 0.02;
                        skin.draw(at, scale, 1., |p| charm_on(p, &mut kit, &d)).unwrap();
                    }
                    let each = (now() - t) as f64 / 300. / 1e4;
                    println!("{name} {scale} 倍：每帧 {each:.3} 毫秒，{hz} 帧/秒时占单核 {:.2}%", each * hz / 10.);
                }
            }
        }
    }
}

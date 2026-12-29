use crate::{gpu::{require, Device}, video::{from_qpc, now}};
use std::{mem::size_of, ptr::null_mut};
use windows::{
    core::{Error, Interface, Result},
    Win32::{
        Foundation::{E_ABORT, E_FAIL},
        Graphics::{Direct3D11::*, Dxgi::{Common::*, *}},
    },
};
use windows_sys::Win32::{Foundation::RECT, Graphics::Gdi::*, UI::WindowsAndMessaging::*};

// 只匹配用户选定的显示器。混合显卡电脑上，桌面复制设备必须建在驱动该屏幕的显卡上。
unsafe fn output(id: isize) -> Result<(IDXGIAdapter, IDXGIOutput1)> {
    let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
    let mut i = 0;
    while let Ok(adapter) = factory.EnumAdapters(i) {
        i += 1;
        let mut j = 0;
        while let Ok(out) = adapter.EnumOutputs(j) {
            j += 1;
            let Ok(desc) = out.GetDesc() else { continue };
            if desc.AttachedToDesktop.as_bool() && desc.Monitor.0 as isize == id {
                if !matches!(desc.Rotation, DXGI_MODE_ROTATION_IDENTITY | DXGI_MODE_ROTATION_UNSPECIFIED) {
                    // 旋转屏的复制纹理仍是面板原始方向，直接取系统合成后的画面。
                    return Err(Error::from_hresult(DXGI_ERROR_UNSUPPORTED));
                }
                return Ok((adapter, out.cast()?));
            }
        }
    }
    Err(Error::from_hresult(DXGI_ERROR_NOT_FOUND))
}

unsafe fn bounds(id: isize) -> Result<RECT> {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as _, ..Default::default() };
    if GetMonitorInfoW(id as _, &mut info) == 0 || info.rcMonitor.right <= info.rcMonitor.left
        || info.rcMonitor.bottom <= info.rcMonitor.top
    {
        return Err(Error::new(E_ABORT, "显示器已断开"));
    }
    Ok(info.rcMonitor)
}

fn size(r: RECT) -> (u32, u32) {
    ((r.right - r.left) as u32, (r.bottom - r.top) as u32)
}

pub struct Desktop {
    id: isize,
    pub size: (u32, u32),
    pub tex: ID3D11Texture2D,
    source: Source,
}

enum Source {
    Duplication(Duplication),
    Gdi(Bitmap),
    Reopening(u8),
}

fn compatible_mode(e: &Error) -> bool {
    matches!(e.code(), DXGI_ERROR_NOT_FOUND | DXGI_ERROR_UNSUPPORTED | DXGI_ERROR_NOT_CURRENTLY_AVAILABLE)
}

impl Desktop {
    pub unsafe fn open(id: isize) -> Result<(Device, Self)> {
        let screen = bounds(id)?;
        let (g, out) = match output(id) {
            Ok((adapter, out)) => match Device::create(Some(&adapter)) {
                Ok(g) => (g, Ok(out)),
                Err(_) => (Device::new()?, Err(Error::from_hresult(DXGI_ERROR_UNSUPPORTED))),
            },
            Err(e) => (Device::new()?, Err(e)),
        };
        let desktop = Self::new(id, screen, &g, out)?;
        Ok((g, desktop))
    }

    unsafe fn new(id: isize, screen: RECT, g: &Device, out: Result<IDXGIOutput1>) -> Result<Self> {
        let (w, h) = size(screen);
        let source = match out.and_then(|out| out.DuplicateOutput(&g.d3d)) {
            Ok(dx) => Source::Duplication(Duplication { dx, held: false, pointer: Pointer::default() }),
            Err(e) if compatible_mode(&e) => Source::Gdi(Bitmap::new(w, h)?),
            Err(e) => return Err(e),
        };
        #[cfg(test)]
        println!("采集方式 {}", if matches!(source, Source::Duplication(_)) { "DXGI" } else { "GDI" });
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as _,
            ..Default::default()
        };
        let mut tex = None;
        g.d3d.CreateTexture2D(&desc, None, Some(&mut tex))?;
        Ok(Self { id, size: (w, h), tex: require(tex)?, source })
    }

    pub unsafe fn next(&mut self, g: &Device) -> Result<Option<i64>> {
        match &mut self.source {
            Source::Duplication(d) => match d.copy(g, &self.tex, self.size) {
                Ok(time) => return Ok(Some(time)),
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
                Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {}
                Err(e) => return Err(e),
            },
            Source::Reopening(_) => {}
            Source::Gdi(bitmap) => {
                let screen = bounds(self.id)?;
                if size(screen) == self.size {
                    let time = now();
                    bitmap.copy(g, &self.tex, screen)?;
                    return Ok(Some(time));
                }
            }
        }
        // 全屏切换或分辨率改变。先释放旧接口，同一进程不能同时复制同一块屏幕两次。
        let id = self.id;
        let screen = bounds(id)?;
        let retries = match self.source {
            Source::Reopening(n) => n,
            _ => 0,
        };
        self.source = Source::Reopening(retries + 1);
        match Self::new(id, screen, g, output(id).map(|(_, out)| out)) {
            Ok(next) => *self = next,
            Err(e) if retries < 10 && matches!(e.code(), DXGI_ERROR_ACCESS_LOST | DXGI_ERROR_MODE_CHANGE_IN_PROGRESS) => {
                std::thread::sleep(std::time::Duration::from_millis(80));
            }
            Err(e) => return Err(e),
        }
        Ok(None)
    }
}

struct Duplication {
    dx: IDXGIOutputDuplication,
    held: bool,
    pointer: Pointer,
}
impl Duplication {
    unsafe fn release(&mut self) -> Result<()> {
        if std::mem::take(&mut self.held) {
            self.dx.ReleaseFrame()?;
        }
        Ok(())
    }
    unsafe fn copy(&mut self, g: &Device, tex: &ID3D11Texture2D, size: (u32, u32)) -> Result<i64> {
        // 到下一帧再归还，系统只需合并等待期间的桌面变化。静止时定期醒来响应停止。
        self.release()?;
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        self.dx.AcquireNextFrame(80, &mut info, &mut resource)?;
        self.held = true;
        let src: ID3D11Texture2D = require(resource)?.cast()?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        src.GetDesc(&mut desc);
        if (desc.Width, desc.Height) != size {
            return Err(Error::from_hresult(DXGI_ERROR_ACCESS_LOST));
        }
        g.ctx.CopyResource(tex, &src);
        self.pointer.draw(g, tex, size, &self.dx, info)?;
        // 只移动鼠标时没有新的桌面时间戳。两者都与声音使用同一个计时器。
        let clock = info.LastPresentTime.max(info.LastMouseUpdateTime);
        Ok(if clock > 0 { from_qpc(clock) } else { now() })
    }
}
impl Drop for Duplication {
    fn drop(&mut self) {
        unsafe { let _ = self.release(); }
    }
}

// 指针已合进桌面时无需再画。硬件指针独立更新，只读写它覆盖的那一小块像素。
#[derive(Default)]
struct Pointer {
    pos: DXGI_OUTDUPL_POINTER_POSITION,
    shape: DXGI_OUTDUPL_POINTER_SHAPE_INFO,
    pixels: Vec<u8>,
    patch: Option<ID3D11Texture2D>,
}
impl Pointer {
    unsafe fn draw(
        &mut self,
        g: &Device,
        tex: &ID3D11Texture2D,
        size: (u32, u32),
        dx: &IDXGIOutputDuplication,
        info: DXGI_OUTDUPL_FRAME_INFO,
    ) -> Result<()> {
        if info.LastMouseUpdateTime != 0 {
            self.pos = info.PointerPosition;
        }
        let len = info.PointerShapeBufferSize;
        if len != 0 {
            self.pixels.resize(len as usize, 0);
            let mut used = 0;
            dx.GetFramePointerShape(len, self.pixels.as_mut_ptr().cast(), &mut used, &mut self.shape)?;
            let s = self.shape;
            let min_pitch = if s.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32 {
                s.Width.div_ceil(8)
            } else {
                s.Width.saturating_mul(4)
            };
            if s.Pitch < min_pitch || u64::from(s.Pitch) * u64::from(s.Height) > u64::from(used.min(len)) {
                self.pixels.clear();
            }
            self.patch = None;
        }
        if !self.pos.Visible.as_bool() || self.pixels.is_empty() {
            return Ok(());
        }
        let s = self.shape;
        let kind = DXGI_OUTDUPL_POINTER_SHAPE_TYPE(s.Type as i32);
        let h = if kind == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME { s.Height / 2 } else { s.Height };
        let p = self.pos.Position;
        let Some(area) = clipped(p.x, p.y, s.Width, h, size) else { return Ok(()) };
        if self.patch.is_none() {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: s.Width,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                CPUAccessFlags: (D3D11_CPU_ACCESS_READ.0 | D3D11_CPU_ACCESS_WRITE.0) as _,
                ..Default::default()
            };
            g.d3d.CreateTexture2D(&desc, None, Some(&mut self.patch))?;
        }
        let patch = self.patch.as_ref().unwrap();
        let ctx = &g.ctx;
        ctx.CopySubresourceRegion(patch, 0, 0, 0, 0, tex, 0, Some(&area));
        let mut map = D3D11_MAPPED_SUBRESOURCE::default();
        ctx.Map(patch, 0, D3D11_MAP_READ_WRITE, 0, Some(&mut map))?;
        let (w, rows) = (area.right - area.left, area.bottom - area.top);
        for row in 0..rows {
            let ptr = map.pData.cast::<u8>().add((row * map.RowPitch) as usize);
            let line = std::slice::from_raw_parts_mut(ptr, w as usize * 4);
            let y = (area.top as i32 - p.y) as u32 + row;
            let x = (area.left as i32 - p.x) as u32;
            blend(line, &self.pixels, kind, s.Pitch, h, x, y);
        }
        ctx.Unmap(patch, 0);
        let part = D3D11_BOX { right: w, bottom: rows, back: 1, ..Default::default() };
        ctx.CopySubresourceRegion(tex, 0, area.left, area.top, 0, patch, 0, Some(&part));
        Ok(())
    }
}

fn clipped(x: i32, y: i32, w: u32, h: u32, size: (u32, u32)) -> Option<D3D11_BOX> {
    let (left, top) = (x.max(0) as u32, y.max(0) as u32);
    let right = (x + w as i32).max(0) as u32;
    let bottom = (y + h as i32).max(0) as u32;
    let (right, bottom) = (right.min(size.0), bottom.min(size.1));
    (right > left && bottom > top).then_some(D3D11_BOX { left, top, right, bottom, front: 0, back: 1 })
}

fn blend(line: &mut [u8], pixels: &[u8], kind: DXGI_OUTDUPL_POINTER_SHAPE_TYPE, pitch: u32, h: u32, x: u32, y: u32) {
    let offset = (y * pitch) as usize;
    for (i, dst) in line.chunks_exact_mut(4).enumerate() {
        let col = i + x as usize;
        if kind == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME {
            // 单色指针的上半幅为与掩码，下半幅为异或掩码。
            let at = offset + col / 8;
            let bit = 0x80 >> (col % 8);
            let and = if pixels[at] & bit != 0 { 255 } else { 0 };
            let xor = if pixels[at + (h * pitch) as usize] & bit != 0 { 255 } else { 0 };
            for v in &mut dst[..3] {
                *v = (*v & and) ^ xor;
            }
        } else {
            let at = offset + col * 4;
            let src = &pixels[at..at + 4];
            let a = src[3] as u16;
            for c in 0..3 {
                dst[c] = if kind == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR {
                    if a == 0 { src[c] } else { dst[c] ^ src[c] }
                } else {
                    ((src[c] as u16 * a + dst[c] as u16 * (255 - a) + 127) / 255) as u8
                };
            }
        }
    }
}

// 无桌面复制输出、显示器旋转或系统的复制名额已满时，直接读取选定屏幕的合成画面。
#[derive(Default)]
struct Bitmap {
    dc: HDC,
    bitmap: HBITMAP,
    bits: *mut std::ffi::c_void,
}
impl Bitmap {
    unsafe fn new(w: u32, h: u32) -> Result<Self> {
        let mut b = Self { dc: CreateCompatibleDC(null_mut()), ..Default::default() };
        let mut info = BITMAPINFO::default();
        info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as _;
        info.bmiHeader.biWidth = w as i32;
        info.bmiHeader.biHeight = -(h as i32);
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        b.bitmap = CreateDIBSection(b.dc, &info, DIB_RGB_COLORS, &mut b.bits, null_mut(), 0);
        if b.dc.is_null() || b.bitmap.is_null() || SelectObject(b.dc, b.bitmap).is_null() {
            return Err(Error::new(E_FAIL, "无法创建桌面位图"));
        }
        Ok(b)
    }
    unsafe fn copy(&self, g: &Device, tex: &ID3D11Texture2D, r: RECT) -> Result<()> {
        let (w, h) = size(r);
        let screen = GetDC(null_mut());
        if screen.is_null() {
            return Err(Error::new(E_FAIL, "无法访问当前桌面"));
        }
        let ok = BitBlt(self.dc, 0, 0, w as _, h as _, screen, r.left, r.top, SRCCOPY | CAPTUREBLT);
        ReleaseDC(null_mut(), screen);
        if ok == 0 {
            return Err(Error::new(E_FAIL, "无法读取桌面画面"));
        }
        let mut cursor = CURSORINFO { cbSize: size_of::<CURSORINFO>() as _, ..Default::default() };
        let mut icon = ICONINFO::default();
        if GetCursorInfo(&mut cursor) != 0 && cursor.flags == CURSOR_SHOWING && GetIconInfo(cursor.hCursor, &mut icon) != 0 {
            let x = cursor.ptScreenPos.x - r.left - icon.xHotspot as i32;
            let y = cursor.ptScreenPos.y - r.top - icon.yHotspot as i32;
            DrawIconEx(self.dc, x, y, cursor.hCursor, 0, 0, 0, null_mut(), DI_NORMAL);
            DeleteObject(icon.hbmMask);
            if !icon.hbmColor.is_null() {
                DeleteObject(icon.hbmColor);
            }
        }
        GdiFlush();
        g.ctx.UpdateSubresource(tex, 0, None, self.bits, w * 4, 0);
        Ok(())
    }
}
impl Drop for Bitmap {
    fn drop(&mut self) {
        unsafe {
            if !self.dc.is_null() {
                DeleteDC(self.dc);
            }
            if !self.bitmap.is_null() {
                DeleteObject(self.bitmap);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::E_ACCESSDENIED;

    #[test]
    fn only_unsupported_or_busy_outputs_use_gdi() {
        for code in [DXGI_ERROR_NOT_FOUND, DXGI_ERROR_UNSUPPORTED, DXGI_ERROR_NOT_CURRENTLY_AVAILABLE] {
            assert!(compatible_mode(&Error::from_hresult(code)));
        }
        for code in [E_ACCESSDENIED, DXGI_ERROR_ACCESS_DENIED, DXGI_ERROR_SESSION_DISCONNECTED, DXGI_ERROR_DEVICE_REMOVED] {
            assert!(!compatible_mode(&Error::from_hresult(code)));
        }
    }

    #[test]
    fn cursor_is_clipped_on_all_edges() {
        let bounds = |x, y| clipped(x, y, 32, 32, (100, 60)).map(|a| (a.left, a.top, a.right, a.bottom));
        assert_eq!(bounds(-10, -5), Some((0, 0, 22, 27)));
        assert_eq!(bounds(90, 59), Some((90, 59, 100, 60)));
        assert_eq!(bounds(100, 0), None);
        assert_eq!(bounds(0, -32), None);
    }

    #[test]
    fn cursor_masks_and_partial_alpha() {
        let mut row = [80; 16];
        blend(&mut row, &[0x30, 0x50], DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME, 1, 1, 0, 0);
        assert_eq!([row[0], row[4], row[8], row[12]], [0, 255, 80, 175]);
        let mut row = [90; 8];
        blend(&mut row, &[11, 22, 33, 0, 255, 0, 1, 255], DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR, 8, 1, 0, 0);
        assert_eq!(&row[..3], &[11, 22, 33]);
        assert_eq!(&row[4..7], &[165, 90, 91]);
        blend(&mut row[..4], &[0, 0, 0, 0, 111, 122, 133, 128], DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR, 8, 1, 1, 0);
        assert_eq!(&row[..3], &[61, 72, 83]);
    }

    #[test]
    #[ignore = "需要已解锁的桌面，分别检查桌面复制与兼容模式"]
    fn desktop_sources() {
        use crate::{codec::{Apartment, Media}, play::download, win::{register, Window, REVIEW}};
        use windows_sys::Win32::{Foundation::POINT, Graphics::Dwm::DwmFlush};
        let _com = Apartment::init().unwrap();
        let _media = Media::init().unwrap();
        assert!(crate::resident::unlocked());
        unsafe {
            let _ = register(Some(DefWindowProcW));
            let rect = RECT { left: 0, top: 0, right: 48, bottom: 48 };
            let style = WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST;
            let patch = Window::new(REVIEW, style, WS_POPUP, null_mut(), rect).unwrap();
            patch.show();
            let id = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) as isize;
            let (g, mut desktop) = Desktop::open(id).unwrap();
            assert!(matches!(desktop.source, Source::Duplication(_)));
            for round in 0..4 {
                if round == 2 {
                    let unsupported = Err(Error::from_hresult(DXGI_ERROR_UNSUPPORTED));
                    desktop = Desktop::new(id, bounds(id).unwrap(), &g, unsupported).unwrap();
                    assert!(matches!(desktop.source, Source::Gdi(_)));
                } else if round == 1 || round == 3 {
                    // 模拟分辨率已变，分别从复制接口和兼容模式重新获取画面。
                    desktop.size = (1, 1);
                    for _ in 0..5 {
                        assert!(desktop.next(&g).unwrap().is_none());
                        if desktop.size != (1, 1) { break; }
                    }
                    assert_eq!(desktop.size, size(bounds(id).unwrap()));
                    assert!(matches!(desktop.source, Source::Duplication(_)));
                }
                for color in [0x186438, 0x443322] {
                    let dc = GetDC(patch.0);
                    SetDCBrushColor(dc, color);
                    FillRect(dc, &rect, GetStockObject(DC_BRUSH));
                    ReleaseDC(patch.0, dc);
                    DwmFlush();
                    DwmFlush();
                    let mut check = |visible: bool| {
                        for _ in 0..5 {
                            if desktop.next(&g).unwrap().is_none() { continue; }
                            let shot = download(&g.d3d, &g.ctx, &desktop.tex, desktop.size).unwrap();
                            let off = (20 * shot.width as usize + 20) * 4;
                            let bgr = &shot.data[off..off + 3];
                            let found = bgr == [(color >> 16) as u8, (color >> 8) as u8, color as u8];
                            if found == visible { return; }
                        }
                        panic!("第 {} 轮色块可见性错误，预期可见 {visible}", round + 1);
                    };
                    check(true);
                    patch.shield(true);
                    DwmFlush();
                    DwmFlush();
                    check(false);
                    patch.shield(false);
                }
            }
        }
    }
}

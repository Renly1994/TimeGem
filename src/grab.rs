// 从回看画面取出图片：放进剪贴板。
use crate::{play::Shot, win::Ui};
use windows_sys::Win32::{
    Foundation::{GlobalFree, HWND},
    System::{DataExchange::*, Memory::*},
};

const CF_DIB: u32 = 8;

unsafe fn put(owner: HWND, format: u32, data: &[u8]) -> Ui<()> {
    let fail = || "剪贴板正被其他软件占用".to_string();
    let mut open = false;
    for _ in 0..10 {
        open = OpenClipboard(owner) != 0;
        if open {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    if !open {
        return Err(fail());
    }
    EmptyClipboard();
    let memory = GlobalAlloc(GMEM_MOVEABLE, data.len());
    let mut done = false;
    if !memory.is_null() {
        let target = GlobalLock(memory);
        if !target.is_null() {
            std::ptr::copy_nonoverlapping(data.as_ptr(), target.cast(), data.len());
            GlobalUnlock(memory);
            // 成功后内存归系统所有。
            done = !SetClipboardData(format, memory).is_null();
        }
        if !done {
            GlobalFree(memory);
        }
    }
    CloseClipboard();
    if done { Ok(()) } else { Err(fail()) }
}

// 自下而上的 24 位位图，各种聊天和办公软件都能粘贴。
fn dib(s: &Shot) -> Vec<u8> {
    let (w, h) = (s.width as usize, s.height as usize);
    let stride = (w * 3 + 3) & !3;
    let mut out = Vec::with_capacity(40 + stride * h);
    for v in [40u32, s.width, s.height, 24 << 16 | 1, 0, (stride * h) as u32, 0, 0, 0, 0] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for row in s.data.chunks_exact(w * 4).rev() {
        out.extend(row.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]));
        out.resize(out.len() + stride - w * 3, 0);
    }
    out
}
pub fn copy_image(owner: HWND, s: &Shot) -> Ui<()> {
    unsafe { put(owner, CF_DIB, &dib(s)) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bitmap_is_bottom_up_and_padded() {
        let s = Shot { width: 1, height: 2, data: vec![1, 2, 3, 255, 4, 5, 6, 255] };
        let d = dib(&s);
        assert_eq!(&d[40..], &[4, 5, 6, 0, 1, 2, 3, 0]);
    }
}

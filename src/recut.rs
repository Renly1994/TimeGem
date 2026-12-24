// 保存前重做片段的开头。视频只能从关键帧解码，片段起点往往落在两个关键帧之间，
// 直接写入文件就会带上起点之前的画面。这里把起点到下一个关键帧的一小段重新编码，其余原样保留。
use crate::{
    codec::{switchable, Apartment, Encoder, Media, Signal},
    gpu::Device,
    play::Player,
    video::{compatible, nals, Clip, Frame, SECOND},
};
use std::{
    sync::{mpsc, Arc},
    time::Duration,
};
use windows::{
    core::{Error, Result},
    Win32::Foundation::{E_FAIL, E_ABORT},
};

// 起点之前是否还带有画面。
pub fn leading(c: &Clip) -> usize {
    c.frames.partition_point(|f| f.time < c.start)
}

pub fn clean(mut c: Clip) -> Clip {
    let lead = leading(&c);
    if lead == 0 || lead >= c.frames.len() {
        return c;
    }
    if c.frames[lead].key {
        c.frames.drain(..lead);
        return c;
    }
    let next = c.frames[lead..].iter().position(|f| f.key).map_or(c.frames.len(), |i| lead + i);
    match opening(&c, lead, next) {
        Ok(fresh) => {
            // 整段都重做过，解码参数也以新的为准。
            if next == c.frames.len() {
                c.header = parameters(&fresh[0].data);
            }
            c.frames.splice(..next, fresh);
        }
        // 无法重新编码时，宁可从稍后的关键帧开始，也不留下起点之前的画面。
        Err(_) if next < c.frames.len() && c.frames[next].time - c.start < 3 * SECOND / 2 => {
            c.frames.drain(..next);
            c.start = c.frames[0].time;
        }
        Err(_) => {}
    }
    c
}

fn parameters(data: &[u8]) -> Arc<[u8]> {
    let units = nals(data).filter(|n| matches!(n[0] & 31, 7 | 8));
    units.flat_map(|n| [0, 0, 0, 1].into_iter().chain(n.iter().copied())).collect()
}

fn opening(c: &Clip, from: usize, to: usize) -> Result<Vec<Frame>> {
    let _com = Apartment::init()?;
    let _media = Media::init()?;
    unsafe {
        let g = Device::new()?;
        let mut player = Player::new(c, g.d3d.clone(), 0)?;
        player.finish_rewind();
        let size = (c.width, c.height);
        let proc = g.processor(size, size, c.fps, true)?;
        let (tx, rx) = mpsc::channel();
        let mut enc = Encoder::open(&g, size, c.profile, &tx, 0, !switchable(&g, size, c.profile))?;
        let slots = (0..3).map(|_| g.surface(&proc, size.0, size.1)).collect::<Result<Vec<_>>>()?;
        let step = SECOND / c.fps as i64;
        let (mut sent, mut ready) = (from, 0);
        let mut out: Vec<Frame> = Vec::with_capacity(to - from);
        while out.len() < to - from {
            while ready > 0 && sent < to && sent - from - out.len() < slots.len() {
                player.render(c, c.frames[sent].time - c.start)?;
                let slot = &slots[(sent - from) % slots.len()];
                g.convert(&proc, &player.sharp.tex, 0, &slot.view)?;
                g.ctx.Flush();
                enc.submit(&slot.sample((sent - from) as i64 * step, step)?, sent == from)?;
                (sent, ready) = (sent + 1, ready - 1);
                if sent == to {
                    enc.drain()?;
                }
            }
            match rx.recv_timeout(Duration::from_secs(3)).map_err(|_| Error::from_hresult(E_ABORT))? {
                Signal::Need(_) => ready += 1,
                Signal::Output(_) => {
                    if let Some(f) = enc.read()? {
                        let time = c.frames[from + out.len()].time;
                        out.push(Frame { time, ..f });
                    }
                }
                Signal::Fault(_, code) => return Err(Error::from_hresult(code)),
                _ => {}
            }
        }
        // 与后面原样保留的部分共用一份解码参数，不一致就不能拼接。
        let whole = to == c.frames.len();
        if !out[0].key || !whole && !compatible(&out[0].data, &c.header) {
            return Err(Error::new(E_FAIL, "两段视频的参数不同"));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::{now, Buffer, Profile, SMOOTH};

    // 用真实的硬件编码器录一段逐渐变亮的画面，返回片段。
    pub unsafe fn sample(seconds: i64, profile: Profile, size: (u32, u32), capped: bool) -> Clip {
        use windows::Win32::Graphics::Direct3D11::ID3D11RenderTargetView;
        let g = Device::new().unwrap();
        let pic = crate::stage::Picture::new(&g.d3d, size.0, size.1).unwrap();
        let mut view: Option<ID3D11RenderTargetView> = None;
        g.d3d.CreateRenderTargetView(&pic.tex, None, Some(&mut view)).unwrap();
        let proc = g.processor(size, size, profile.fps(), true).unwrap();
        let (tx, rx) = mpsc::channel();
        let mut enc = Encoder::open(&g, size, profile, &tx, 0, capped).unwrap();
        let slots: Vec<_> = (0..3).map(|_| g.surface(&proc, size.0, size.1).unwrap()).collect();
        let step = SECOND / profile.fps() as i64;
        let total = (seconds * profile.fps() as i64) as usize;
        let mut buffer = Buffer::new(profile, size.0, size.1);
        let (mut sent, mut got, mut ready) = (0usize, 0usize, 0);
        while got < total {
            while ready > 0 && sent < total && sent - got < 3 {
                let v = sent as f32 / total as f32;
                g.ctx.ClearRenderTargetView(view.as_ref().unwrap(), &[v, v, v, 1.]);
                g.convert(&proc, &pic.tex, 0, &slots[sent % 3].view).unwrap();
                g.ctx.Flush();
                enc.submit(&slots[sent % 3].sample(sent as i64 * step, step).unwrap(), sent % profile.fps() as usize == 0).unwrap();
                (sent, ready) = (sent + 1, ready - 1);
            }
            match rx.recv_timeout(Duration::from_secs(3)).unwrap() {
                Signal::Need(_) => ready += 1,
                Signal::Output(_) => {
                    if let Some(f) = enc.read().unwrap() {
                        assert!(buffer.push(f.time + SECOND, f.key, f.data));
                        got += 1;
                    }
                }
                other => panic!("{other:?}"),
            }
        }
        buffer.snapshot(SECOND + total as i64 * step)
    }
    #[test]
    #[ignore]
    fn switching_is_checked_quickly() {
        let _com = Apartment::init().unwrap();
        let _media = Media::init().unwrap();
        let g = unsafe { Device::new().unwrap() };
        let begin = now();
        let yes = switchable(&g, (1920, 1080), Profile { quality: SMOOTH, seconds: 60 });
        println!("可中途切换：{yes}，用时 {:.0} 毫秒", (now() - begin) as f64 / 1e4);
    }
    // 需要硬件编码器：cargo test recut -- --ignored
    #[test]
    #[ignore]
    fn nothing_before_the_start_is_saved() {
        let _com = Apartment::init().unwrap();
        let _media = Media::init().unwrap();
        for capped in [false, true] {
            let whole = unsafe { sample(4, Profile { quality: SMOOTH, seconds: 60 }, (640, 360), capped) };
            let clip = whole.clone().cut(SECOND * 3 / 2, SECOND * 7 / 2);
            assert!(leading(&clip) > 0);
            let begin = now();
            let done = clean(clip.clone());
            println!("重做开头用时 {:.0} 毫秒", (now() - begin) as f64 / 1e4);
            assert_eq!((leading(&done), done.start, done.duration()), (0, clip.start, 2 * SECOND));
            assert_eq!(done.frames.len(), clip.frames.len() - leading(&clip));
            // 逐帧核对亮度，拼接处前后都要能正常解码。
            unsafe {
                let g = Device::new().unwrap();
                let mut p = Player::new(&done, g.d3d.clone(), 0).unwrap();
                p.finish_rewind();
                for f in &done.frames {
                    p.render(&done, f.time - done.start).unwrap();
                    let shot = p.shot().unwrap();
                    let want = (f.time - SECOND) as f32 / (4 * SECOND) as f32 * 255.;
                    let got = shot.data[shot.data.len() / 2 / 4 * 4] as f32;
                    assert!((got - want).abs() < 6., "{} {got} {want}", f.time);
                }
            }
            // 不到一个关键帧间隔的片段会整段重做，解码参数随之更新。
            let part = whole.clone().cut(SECOND * 23 / 10, SECOND * 27 / 10);
            let short = clean(part.clone());
            assert_eq!((leading(&short), short.frames.len()), (0, part.frames.len() - leading(&part)));
            assert!(compatible(&short.header, &short.frames[0].data));
            if let Ok(dir) = std::env::var("TIMEGEM_SAVE") {
                let path = format!("{dir}/short_{capped}.mp4");
                assert!(crate::mp4::save(std::path::Path::new(&path), &short).unwrap());
                let path = format!("{dir}/recut_{capped}.mp4");
                let _ = std::fs::remove_file(&path);
                assert!(crate::mp4::save(std::path::Path::new(&path), &clip).unwrap());
            }
        }
    }
}

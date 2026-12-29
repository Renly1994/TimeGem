use crate::audio::Track;
use std::{collections::VecDeque, sync::Arc};
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

pub const SECOND: i64 = 10_000_000;

pub fn now() -> i64 {
    let mut t = 0;
    unsafe {
        QueryPerformanceCounter(&mut t);
    }
    from_qpc(t)
}

pub fn from_qpc(t: i64) -> i64 {
    static FREQ: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    let freq = *FREQ.get_or_init(|| unsafe {
        let mut f = 0;
        QueryPerformanceFrequency(&mut f);
        f
    });
    if freq == SECOND {
        t
    } else {
        ((t as i128 * SECOND as i128) / freq as i128) as i64
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Profile {
    // 编号写入设置，只能追加，不能改动已有的含义。
    pub quality: u8,
    pub seconds: u32,
}
pub const STANDARD: u8 = 0;
pub const ECO: u8 = 1;
pub const SMOOTH: u8 = 2;
pub const SHARP: u8 = 3;

impl Default for Profile {
    fn default() -> Self {
        Self { quality: STANDARD, seconds: 60 }
    }
}
impl Profile {
    pub fn fps(self) -> u32 {
        match self.quality {
            ECO => 20,
            SMOOTH | SHARP => 60,
            _ => 30,
        }
    }
    pub fn bitrate(self) -> u32 {
        match self.quality {
            ECO => 2_000_000,
            SMOOTH => 8_000_000,
            SHARP => 14_000_000,
            _ if self.seconds > 60 => 3_000_000,
            _ => 4_000_000,
        }
    }
    // 画面一直很复杂时，画面与声音缓存大约占用的字节数。
    pub fn estimate(self) -> usize {
        self.seconds as usize * (self.bitrate() as usize / 8 + 24_000)
    }
    // 缓存的安全上限，留出码率波动的余量，但不超过物理内存的三分之一。
    fn limit(self) -> usize {
        let floor = if self.seconds <= 60 { 64 } else { 288 } << 20;
        (self.estimate() * 7 / 5 + (16 << 20)).max(floor).min(memory() / 3)
    }
    pub fn size(self, w: u32, h: u32) -> (u32, u32) {
        let edge = match self.quality {
            ECO => 720.,
            SHARP => 1440.,
            _ => 1080.,
        };
        let ratio = (edge / w.min(h) as f64).min(edge * 16. / 9. / w.max(h) as f64).min(1.);
        let fit = |v: u32| (((v as f64 * ratio + 1.) as u32) & !1).max(2);
        (fit(w), fit(h))
    }
}

fn memory() -> usize {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 { 4 << 30 } else { m.ullTotalPhys as usize }
}

#[derive(Clone)]
pub struct Frame {
    pub time: i64,
    pub key: bool,
    pub data: Arc<[u8]>,
}

#[derive(Clone, Default)]
pub struct Clip {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub profile: Profile,
    pub start: i64,
    pub end: i64,
    pub header: Arc<[u8]>,
    pub frames: Vec<Frame>,
    pub sound: Track,
}
impl Clip {
    pub fn duration(&self) -> i64 {
        (self.end - self.start).max(0)
    }
    pub fn key_before(&self, t: i64) -> usize {
        let end = self.frames.partition_point(|f| f.time <= t);
        self.frames[..end].iter().rposition(|f| f.key).unwrap_or(0)
    }
    // 起点之前只保留解码首帧所需的数据。停留很久的静态帧从零秒算起。
    pub fn tail(mut self, seconds: u32) -> Self {
        if self.frames.is_empty() {
            return self;
        }
        self.start = self.start.max(self.end - seconds as i64 * SECOND);
        self.align();
        self
    }
    // 只留下从 from 到 to 的一段，两者都以片段起点为零。
    pub fn cut(mut self, from: i64, to: i64) -> Self {
        let from = from.clamp(0, self.duration());
        let to = to.clamp(from, self.duration());
        if self.frames.is_empty() || (from, to) == (0, self.duration()) {
            return self;
        }
        self.end = self.start + to;
        self.start += from;
        let n = self.frames.partition_point(|f| f.time < self.end).max(1);
        self.frames.truncate(n);
        self.align();
        self
    }
    fn align(&mut self) {
        self.frames.drain(..self.key_before(self.start));
        let n = self.frames.partition_point(|f| f.time <= self.start);
        if n > 0 {
            let correction = self.start - self.frames[n - 1].time;
            for f in &mut self.frames[..n] {
                f.time += correction;
            }
        }
        self.sound.trim(self.start);
    }
    // 画面突然变化的时刻（弹窗、切换窗口、转场）。变化越大，压缩包越大，因此不必解码。
    pub fn changes(&self, most: usize) -> Vec<i64> {
        const WINDOW: usize = 30;
        let mut recent: VecDeque<usize> = VecDeque::new();
        let mut found: Vec<(i64, f32)> = Vec::new();
        for f in self.frames.iter().filter(|f| !f.key) {
            let size = f.data.len();
            if recent.len() >= 5 && f.time > self.start {
                let mut sorted: Vec<_> = recent.iter().copied().collect();
                sorted.sort_unstable();
                let usual = sorted[sorted.len() / 2].max(1500);
                let ratio = size as f32 / usual as f32;
                if ratio > 6. {
                    let at = f.time - self.start;
                    match found.last_mut() {
                        // 一次变化常常连着几帧都大，只记最早的时刻。
                        Some((t, r)) if at - *t < SECOND * 3 / 2 => *r = r.max(ratio),
                        _ => found.push((at, ratio)),
                    }
                }
            }
            recent.push_back(size);
            if recent.len() > WINDOW {
                recent.pop_front();
            }
        }
        found.sort_by(|a, b| b.1.total_cmp(&a.1));
        found.truncate(most);
        let mut out: Vec<_> = found.into_iter().map(|f| f.0).collect();
        out.sort_unstable();
        out
    }
}

#[derive(Clone, Copy, Default)]
pub struct Meter {
    #[cfg(test)]
    pub bytes: usize,
    pub available: i64,
    pub frames: u64,
}

pub struct Buffer {
    profile: Profile,
    width: u32,
    height: u32,
    data: VecDeque<Frame>,
    header: Arc<[u8]>,
    count: u64,
    bytes: usize,
    limit: usize,
}
impl Buffer {
    pub fn new(profile: Profile, width: u32, height: u32) -> Self {
        Self {
            profile,
            width,
            height,
            data: VecDeque::new(),
            header: Arc::from([]),
            count: 0,
            bytes: 0,
            limit: profile.limit(),
        }
    }
    pub fn push(&mut self, time: i64, mut key: bool, data: Arc<[u8]>) -> bool {
        if data.is_empty() || self.data.back().is_some_and(|f| f.time >= time) {
            return true;
        }
        let mut header = Vec::new();
        for nal in nals(&data) {
            match nal[0] & 31 {
                7 | 8 => {
                    header.extend_from_slice(&[0, 0, 0, 1]);
                    header.extend_from_slice(nal);
                }
                5 => {
                    key = true;
                    break;
                }
                1 => break,
                _ => (),
            }
        }
        if key
            && header.len() > 4
            && header[4] & 31 == 7
            && header.as_slice() != self.header.as_ref()
            && nals(&header).any(|n| n[0] & 31 == 8)
        {
            self.header = header.into();
        }
        if self.data.is_empty() && !key {
            return true;
        }
        self.bytes += data.len();
        self.count += 1;
        self.data.push_back(Frame { time, key, data });
        if key || self.bytes > self.limit {
            self.expire(time);
        }
        self.bytes <= self.limit
    }
    fn expire(&mut self, time: i64) {
        let cutoff = time - self.profile.seconds as i64 * SECOND;
        // 按关键帧整组淘汰，防止保留的视频从不可解码的帧开始。
        while let Some(next) = self.data.iter().skip(1).find(|x| x.key) {
            if next.time > cutoff && self.bytes <= self.limit {
                break;
            }
            loop {
                if let Some(old) = self.data.pop_front() {
                    self.bytes -= old.data.len();
                }
                if self.data.front().is_none_or(|f| f.key) {
                    break;
                }
            }
        }
    }
    pub fn meter(&mut self, t: i64) -> Meter {
        // 桌面长时间静止时不会收到新帧，也要淘汰过期数据。
        self.expire(t);
        Meter {
            #[cfg(test)]
            bytes: self.bytes,
            frames: self.count,
            available: self
                .data
                .front()
                .map_or(0, |f| (t - f.time).clamp(0, self.profile.seconds as i64 * SECOND)),
        }
    }
    pub fn snapshot(&mut self, t: i64) -> Clip {
        Clip {
            width: self.width,
            height: self.height,
            fps: self.profile.fps(),
            profile: self.profile,
            start: t - self.meter(t).available,
            end: t,
            header: self.header.clone(),
            frames: self.data.iter().take_while(|f| f.time <= t).cloned().collect(),
            sound: Track::default(),
        }
    }
}

// 序列参数中决定能否解码的部分，不含附加的显示与码流描述。
// 编码器换了码率控制方式后，只有附加描述会变，两段视频仍可共用一份参数。
fn essence(sps: &[u8]) -> Option<Vec<u32>> {
    let mut raw = Vec::with_capacity(sps.len());
    let mut zeros = 0;
    for &b in sps.get(1..)? {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        raw.push(b);
    }
    let mut at = 0usize;
    let mut bit = || {
        let v = raw.get(at / 8).map(|b| (b >> (7 - at % 8)) as u32 & 1);
        at += 1;
        v
    };
    let mut out = Vec::new();
    for _ in 0..24 {
        out.push(bit()?);
    }
    let profile = out[..8].iter().fold(0, |a, b| a << 1 | b);
    fn golomb(bit: &mut impl FnMut() -> Option<u32>) -> Option<u32> {
        let mut n = 0;
        while bit()? == 0 {
            n += 1;
            if n > 31 {
                return None;
            }
        }
        let mut v = 1u32;
        for _ in 0..n {
            v = v << 1 | bit()?;
        }
        Some(v - 1)
    }
    out.push(golomb(&mut bit)?);
    if matches!(profile, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128) {
        let chroma = golomb(&mut bit)?;
        out.push(chroma);
        if chroma == 3 {
            out.push(bit()?);
        }
        out.push(golomb(&mut bit)?);
        out.push(golomb(&mut bit)?);
        out.push(bit()?);
        // 自定义量化矩阵很少见，遇到就不冒险拼接。
        if bit()? != 0 {
            return None;
        }
    }
    out.push(golomb(&mut bit)?);
    let order = golomb(&mut bit)?;
    out.push(order);
    match order {
        0 => out.push(golomb(&mut bit)?),
        2 => {}
        _ => return None,
    }
    out.push(golomb(&mut bit)?);
    out.push(bit()?);
    out.push(golomb(&mut bit)?);
    out.push(golomb(&mut bit)?);
    let frame = bit()?;
    out.push(frame);
    if frame == 0 {
        out.push(bit()?);
    }
    out.push(bit()?);
    let crop = bit()?;
    out.push(crop);
    if crop != 0 {
        for _ in 0..4 {
            out.push(golomb(&mut bit)?);
        }
    }
    Some(out)
}
// 两份片头参数能否用于同一条视频轨道。
pub fn compatible(a: &[u8], b: &[u8]) -> bool {
    let find = |data: &[u8], id: u8| nals(data).find(|n| n[0] & 31 == id).map(<[u8]>::to_vec);
    let (Some(p), Some(q)) = (find(a, 8), find(b, 8)) else { return false };
    let (Some(s), Some(t)) = (find(a, 7), find(b, 7)) else { return false };
    p == q && (s == t || essence(&s).is_some_and(|e| Some(e) == essence(&t)))
}

// 硬件编码器的 Annex B 数据在每个单元前可能有三或四个起始字节。
pub fn nals(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    fn next(bytes: &[u8]) -> Option<(usize, usize)> {
        let mut i = 2;
        while i < bytes.len() {
            if bytes[i] == 1 && bytes[i - 1] == 0 && bytes[i - 2] == 0 {
                let begin = if i > 2 && bytes[i - 3] == 0 { i - 3 } else { i - 2 };
                return Some((begin, i + 1));
            }
            i += if bytes[i] > 1 { 3 } else { 1 };
        }
        None
    }
    let mut remaining = next(data).map(|(_, n)| &data[n..]).unwrap_or_default();
    std::iter::from_fn(move || loop {
        if remaining.is_empty() {
            return None;
        }
        let (end, start) = next(remaining).unwrap_or((remaining.len(), remaining.len()));
        let unit = &remaining[..end];
        remaining = &remaining[start..];
        if !unit.is_empty() {
            return Some(unit);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn packet(key: bool) -> Arc<[u8]> {
        Arc::from([0, 0, 1, if key { 0x65 } else { 0x41 }, 0x50])
    }
    #[test]
    fn keeps_key_and_freezes_the_click() {
        let mut r = Buffer::new(Profile::default(), 1920, 1080);
        for n in 0..=259 {
            assert!(r.push(n * SECOND / 2, false, packet(n % 2 == 0)));
        }
        let click = 129 * SECOND + SECOND / 4;
        let clip = r.snapshot(click);
        assert_eq!(clip.duration(), 60 * SECOND);
        assert!(clip.frames[0].key);
        assert!(clip.frames.last().unwrap().time <= click);
        assert!(Arc::ptr_eq(&clip.frames[0].data, &r.data[0].data));
        for n in 130..=212 {
            r.push(n * SECOND, true, packet(true));
        }
        let short = clip.tail(10);
        assert_eq!(short.duration(), 10 * SECOND);
        assert_eq!(short.frames[0].time, click - 10 * SECOND);
        assert_eq!(short.end, click);
    }
    #[test]
    fn static_hold_and_short_history() {
        let mut r = Buffer::new(Profile::default(), 1280, 720);
        r.push(0, true, packet(true));
        assert_eq!(r.snapshot(3 * SECOND).tail(10).duration(), 3 * SECOND);
        let clip = r.snapshot(5700 * SECOND).tail(10);
        assert_eq!(clip.frames[0].time, clip.start);
        assert_eq!(clip.duration(), 10 * SECOND);
        assert_eq!(clip.frames.len(), 1);
    }
    #[test]
    fn idle_screen_releases_old_groups() {
        let mut r = Buffer::new(Profile::default(), 1280, 720);
        for n in 0..=81 {
            assert!(r.push(n * SECOND / 2, false, packet(n % 2 == 0)));
        }
        let held = r.snapshot(41 * SECOND).tail(10);
        let meter = r.meter(800 * SECOND);
        assert_eq!(meter.available, 60 * SECOND);
        assert_eq!(meter.bytes, 10);
        assert_eq!(r.data.len(), 2);
        assert!(r.data[0].key);
        assert_eq!(held.frames.len(), 20);
        assert_eq!(held.duration(), 10 * SECOND);
    }
    #[test]
    fn byte_limit_and_non_key() {
        let mut b = Buffer::new(Profile::default(), 640, 360);
        b.limit = 15;
        b.push(0, false, packet(false));
        assert!(b.data.is_empty());
        for i in 1..50 {
            assert!(b.push(i, false, packet(i % 2 == 1)));
            assert!(b.data[0].key);
        }
        assert!(b.bytes <= 15);
    }
    #[test]
    fn cut_keeps_only_the_chosen_range() {
        let frames = (0..40).map(|i| Frame { time: i * SECOND / 4, key: i % 4 == 0, data: packet(i % 4 == 0) }).collect();
        let clip = Clip { end: 10 * SECOND, frames, ..Default::default() };
        let part = clip.clone().cut(SECOND * 5 / 2, 6 * SECOND);
        assert_eq!((part.start, part.end), (SECOND * 5 / 2, 6 * SECOND));
        assert_eq!(part.frames[0].time, 2 * SECOND);
        assert!(part.frames[0].key && part.frames.last().unwrap().time < part.end);
        assert_eq!(clip.clone().cut(0, 10 * SECOND).frames.len(), 40);
        assert_eq!(clip.cut(9 * SECOND, 2 * SECOND).duration(), 0);
    }
    #[test]
    fn sudden_changes_are_found_without_decoding() {
        let frame = |i: i64| {
            let n = if i == 100 || i == 101 { 60_000 } else if i == 200 { 30_000 } else { 900 };
            Frame { time: i * SECOND / 30, key: i % 30 == 0, data: vec![1; if i % 30 == 0 { 90_000 } else { n }].into() }
        };
        let clip = Clip { end: 10 * SECOND, frames: (0..300).map(frame).collect(), ..Default::default() };
        assert_eq!(clip.changes(12), vec![100 * SECOND / 30, 200 * SECOND / 30]);
        assert_eq!(clip.changes(1), vec![100 * SECOND / 30]);
    }
    #[test]
    fn only_descriptive_parameters_may_differ() {
        let sps: [&[u8]; 2] = [
            &[0x27, 0x64, 0, 0x2a, 0xac, 0x2b, 0x40, 0x3c, 1, 0x13, 0xf2, 0xe0, 0x22, 0, 0, 3, 0, 2, 0, 0, 3, 0, 0xf1, 0xd0, 0x80],
            &[0x27, 0x64, 0, 0x2a, 0xac, 0x2b, 0x40, 0x3c, 1, 0x13, 0xf2, 0xe0, 0x22, 0, 0, 3, 0, 2, 0, 0, 3, 0, 0xf1, 0x1b, 0x43],
        ];
        let header = |s: &[u8], p: u8| [&[0, 0, 0, 1], s, &[0, 0, 0, 1, 0x28, p, 0x3c, 0xb0]].concat();
        assert!(compatible(&header(sps[0], 0xee), &header(sps[1], 0xee)));
        assert!(!compatible(&header(sps[0], 0xee), &header(sps[1], 0xef)));
        let mut wide = sps[0].to_vec();
        wide[7] = 0x34;
        assert!(!compatible(&header(sps[0], 0xee), &header(&wide, 0xee)));
    }
    #[test]
    fn mixed_prefixes() {
        let bytes = [0, 0, 0, 1, 103, 66, 1, 0, 0, 3, 1, 0, 0, 1, 104, 23, 0, 0, 0, 1, 101, 107];
        let parts: Vec<_> = nals(&bytes).collect();
        assert_eq!(parts, vec![&bytes[4..11], &bytes[14..16], &bytes[20..22]]);
    }
    #[test]
    fn partial_header_does_not_replace_sps() {
        let mut b = Buffer::new(Profile::default(), 640, 360);
        b.push(0, true, Arc::from([0, 0, 1, 103, 66, 0, 0, 1, 104, 6, 0, 0, 1, 101, 14]));
        b.push(1, false, Arc::from([0, 0, 1, 104, 6, 0, 0, 1, 65, 10]));
        b.push(2, true, Arc::from([0, 0, 1, 103, 77, 0, 0, 1, 101, 12]));
        assert_eq!(nals(&b.header).map(|u| u[0] & 31).collect::<Vec<_>>(), vec![7, 8]);
    }
    #[test]
    fn aspect_ratio() {
        let full = Profile::default();
        assert_eq!(full.size(2560, 1600), (1728, 1080));
        assert_eq!(full.size(2160, 3840), (1080, 1920));
        assert_eq!(full.size(3840, 2160), (1920, 1080));
        assert_eq!(Profile { quality: SHARP, ..full }.size(3840, 2160), (2560, 1440));
        assert_eq!(Profile { quality: SHARP, ..full }.size(1920, 1080), (1920, 1080));
    }
}

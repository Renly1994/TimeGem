use crate::audio::Track;
use std::{collections::VecDeque, sync::Arc};
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

pub const SECOND: i64 = 10_000_000;

pub fn now() -> i64 {
    static FREQ: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    let freq = *FREQ.get_or_init(|| unsafe {
        let mut f = 0;
        QueryPerformanceFrequency(&mut f);
        f
    });
    let mut t = 0;
    unsafe {
        QueryPerformanceCounter(&mut t);
    }
    if freq == SECOND {
        t
    } else {
        ((t as i128 * SECOND as i128) / freq as i128) as i64
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Profile {
    pub eco: bool,
    pub seconds: u32,
}

impl Default for Profile {
    fn default() -> Self {
        Self { eco: false, seconds: 60 }
    }
}
impl Profile {
    pub fn fps(self) -> u32 {
        if self.eco {
            20
        } else {
            30
        }
    }
    pub fn bitrate(self) -> u32 {
        if self.eco {
            2_000_000
        } else if self.seconds > 60 {
            3_000_000
        } else {
            4_000_000
        }
    }
    pub fn size(self, w: u32, h: u32) -> (u32, u32) {
        let edge = if self.eco { 720. } else { 1080. };
        let ratio = (edge / w.min(h) as f64).min(edge * 16. / 9. / w.max(h) as f64).min(1.);
        let fit = |v: u32| (((v as f64 * ratio + 1.) as u32) & !1).max(2);
        (fit(w), fit(h))
    }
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
        self.frames.drain(..self.key_before(self.start));
        let n = self.frames.partition_point(|f| f.time <= self.start);
        if n > 0 {
            let correction = self.start - self.frames[n - 1].time;
            for f in &mut self.frames[..n] {
                f.time += correction;
            }
        }
        self.sound.trim(self.start);
        self
    }
}

#[derive(Clone, Copy, Default)]
pub struct Meter {
    #[cfg_attr(not(test), allow(dead_code))]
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
            limit: (if profile.seconds <= 60 { 64 } else { 288 }) << 20,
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
            start: t - self.meter(t).available,
            end: t,
            header: self.header.clone(),
            frames: self.data.iter().take_while(|f| f.time <= t).cloned().collect(),
            sound: Track::default(),
        }
    }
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
    }
}

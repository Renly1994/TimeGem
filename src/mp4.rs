use crate::{
    audio::{self, Aac},
    video::{nals, Clip, SECOND},
};
use std::{
    fs::File,
    io::{self, BufWriter, Seek, SeekFrom, Write},
    path::Path,
};

const SCALE: u32 = 90_000;
const MATRIX: [u32; 9] = [65536, 0, 0, 0, 65536, 0, 0, 0, 0x4000_0000];

#[derive(Default)]
struct Index(Vec<u8>);
impl Index {
    fn bytes(&mut self, x: &[u8]) {
        self.0.extend_from_slice(x)
    }
    fn short(&mut self, x: u16) {
        self.bytes(&x.to_be_bytes());
    }
    fn words(&mut self, x: &[u32]) {
        for v in x {
            self.bytes(&v.to_be_bytes())
        }
    }
    fn atom(&mut self, tag: &[u8; 4], body: impl FnOnce(&mut Self)) {
        let begin = self.0.len();
        self.words(&[0]);
        self.bytes(tag);
        body(self);
        let size = (self.0.len() - begin) as u32;
        self.0[begin..begin + 4].copy_from_slice(&size.to_be_bytes());
    }
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "视频缺少有效的 H.264 关键帧")
}

// 返回声音是否完整写入。声音编码失败时仍保存画面。
pub fn save(path: &Path, clip: &Clip) -> io::Result<bool> {
    let clip = &crate::recut::clean(clip.clone());
    let sound = audio::encode(clip);
    let complete = sound.is_ok();
    let sound = sound.ok().flatten();
    let file = File::create_new(path)?;
    let mut writer = BufWriter::with_capacity(256 * 1024, file);
    let result = mux(&mut writer, clip, sound.as_ref()).and_then(|_| writer.flush());
    if result.is_err() {
        drop(writer);
        let _ = std::fs::remove_file(path);
    }
    result.map(|_| complete)
}

// 一条轨道在文件中的分块：每块的起始位置与其中的包数。
#[derive(Default)]
struct Chunks(Vec<(u32, u32)>);
impl Chunks {
    fn add(&mut self, at: u32, fresh: bool) {
        match self.0.last_mut() {
            Some((_, n)) if !fresh => *n += 1,
            _ => self.0.push((at, 1)),
        }
    }
    fn tables(&self, b: &mut Index, sizes: &[u32]) {
        b.atom(b"stsc", |b| {
            let runs: Vec<_> =
                (0..self.0.len()).filter(|&i| i == 0 || self.0[i].1 != self.0[i - 1].1).collect();
            b.words(&[0, runs.len() as _]);
            for i in runs {
                b.words(&[i as u32 + 1, self.0[i].1, 1]);
            }
        });
        b.atom(b"stsz", |b| {
            b.words(&[0, 0, sizes.len() as _]);
            b.words(sizes);
        });
        b.atom(b"stco", |b| {
            b.words(&[0, self.0.len() as _]);
            for c in &self.0 {
                b.words(&[c.0]);
            }
        });
    }
}

// 声音轨道。末包补齐的静音由剪辑表截掉。
fn sound_track(b: &mut Index, a: &Aac, duration: u32, chunks: &Chunks, sizes: &[u32]) {
    b.atom(b"trak", |b| {
        b.atom(b"tkhd", |b| {
            b.words(&[7, 0, 0, 2, 0, duration, 0, 0, 1, 0x0100_0000]);
            b.words(&MATRIX);
            b.words(&[0, 0]);
        });
        b.atom(b"edts", |b| b.atom(b"elst", |b| b.words(&[0, 1, duration, 0, 65536])));
        b.atom(b"mdia", |b| {
            let length = a.packets.len() as u32 * audio::PACKET;
            b.atom(b"mdhd", |b| b.words(&[0, 0, 0, audio::RATE as u32, length, 0x55c4_0000]));
            b.atom(b"hdlr", |b| {
                b.words(&[0, 0]);
                b.bytes(b"soun");
                b.words(&[0; 3]);
                b.bytes(b"TimeGem\0");
            });
            b.atom(b"minf", |b| {
                b.atom(b"smhd", |b| b.words(&[0, 0]));
                b.atom(b"dinf", |b| {
                    b.atom(b"dref", |b| {
                        b.words(&[0, 1]);
                        b.atom(b"url ", |b| b.words(&[1]));
                    })
                });
                b.atom(b"stbl", |b| {
                    b.atom(b"stsd", |b| {
                        b.words(&[0, 1]);
                        b.atom(b"mp4a", |b| {
                            b.words(&[0, 1, 0, 0, 2 << 16 | 16, 0, (audio::RATE as u32) << 16]);
                            b.atom(b"esds", |b| {
                                let n = a.config.len() as u8;
                                b.words(&[0]);
                                b.bytes(&[3, 23 + n, 0, 2, 0, 4, 15 + n, 0x40, 0x15, 0, 0, 0]);
                                b.words(&[192_000, 192_000]);
                                b.bytes(&[5, n]);
                                b.bytes(&a.config);
                                b.bytes(&[6, 1, 2]);
                            });
                        });
                    });
                    b.atom(b"stts", |b| b.words(&[0, 1, a.packets.len() as _, audio::PACKET]));
                    chunks.tables(b, sizes);
                });
            });
        });
    });
}

// 直接把缓存中的压缩包分段写入文件，只在内存里生成片头、时长表与帧索引。
pub fn mux(w: &mut (impl Write + Seek), clip: &Clip, sound: Option<&Aac>) -> io::Result<()> {
    let first = clip.frames.first().filter(|f| f.key).ok_or_else(invalid)?;
    let parameter = |id: u8| {
        nals(&first.data)
            .chain(nals(&clip.header))
            .find(|n| n[0] & 31 == id && n.len() <= u16::MAX as usize)
            .ok_or_else(invalid)
    };
    let sps = parameter(7)?;
    let pps = parameter(8)?;
    if sps.len() < 4 || clip.duration() == 0 {
        return Err(invalid());
    }
    let mut head = Index::default();
    head.atom(b"ftyp", |b| {
        b.bytes(b"isom");
        b.words(&[512]);
        b.bytes(b"isomiso2avc1mp41");
    });
    w.write_all(&head.0)?;
    let start = head.0.len() as u32;
    w.write_all(b"\0\0\0\0mdat")?;
    let mut sizes = Vec::with_capacity(clip.frames.len());
    let mut keys = Vec::new();
    let mut times: Vec<(u32, u32)> = Vec::new();
    let ticks = |t: i64| ((t * SCALE as i64 + SECOND / 2) / SECOND).max(0) as u32;
    let duration = ticks(clip.duration());
    // 解码所需的预备帧留在剪辑表之外，避免长时间静止使起点偏移。
    let lead = clip.frames.partition_point(|f| f.time < clip.start) as u32;
    let mut previous = 0;
    let mut total = 8u32;
    let (mut video, mut voice) = (Chunks::default(), Chunks::default());
    let packets = sound.map_or(&[][..], |s| &s.packets);
    let mut spoken = 0;
    // 把某一时刻之前的声音穿插写在画面之间，播放时不必来回寻址。
    let mut speak = |w: &mut dyn Write, until: i64, total: &mut u32| -> io::Result<()> {
        let count = ((until * audio::RATE / SECOND).max(0) as usize / audio::PACKET as usize).min(packets.len());
        let begin = spoken;
        while spoken < count {
            voice.add(start + *total, spoken == begin);
            w.write_all(&packets[spoken])?;
            *total += packets[spoken].len() as u32;
            spoken += 1;
        }
        Ok(())
    };
    for (i, frame) in clip.frames.iter().enumerate() {
        if frame.key {
            speak(w, frame.time - clip.start, &mut total)?;
        }
        video.add(start + total, frame.key);
        let mut size = 0u32;
        for nal in nals(&frame.data) {
            if matches!(nal[0] & 31, 7..=9) {
                continue;
            }
            let n = nal.len() as u32;
            w.write_all(&n.to_be_bytes())?;
            w.write_all(nal)?;
            size += 4 + n;
        }
        if size == 0 {
            return Err(invalid());
        }
        if frame.key {
            keys.push(i as u32 + 1)
        }
        sizes.push(size);
        total += size;
        let end = if (i as u32) < lead {
            i as u32 + 1
        } else {
            let t = clip.frames.get(i + 1).map_or(clip.end, |f| f.time);
            lead + ticks(t - clip.start)
        }
        .max(previous + 1);
        let dt = end - previous;
        previous = end;
        match times.last_mut() {
            Some((n, last)) if *last == dt => *n += 1,
            _ => times.push((1, dt)),
        }
    }
    speak(w, i64::MAX / audio::RATE, &mut total)?;
    w.seek(SeekFrom::Start(start.into()))?;
    w.write_all(&total.to_be_bytes())?;
    w.seek(SeekFrom::Start((start + total).into()))?;
    let mut index = Index::default();
    index.atom(b"moov", |b| {
        b.atom(b"mvhd", |b| {
            b.words(&[0, 0, 0, SCALE, duration, 65536, 0x0100_0000, 0, 0]);
            b.words(&MATRIX);
            b.words(&[0, 0, 0, 0, 0, 0, 3]);
        });
        b.atom(b"trak", |b| {
            b.atom(b"tkhd", |b| {
                b.words(&[7, 0, 0, 1, 0, duration, 0, 0, 0, 0]);
                b.words(&MATRIX);
                b.words(&[clip.width << 16, clip.height << 16]);
            });
            if lead != 0 {
                b.atom(b"edts", |b| b.atom(b"elst", |b| b.words(&[0, 1, duration, lead, 65536])));
            }
            b.atom(b"mdia", |b| {
                b.atom(b"mdhd", |b| b.words(&[0, 0, 0, SCALE, previous, 0x55c4_0000]));
                b.atom(b"hdlr", |b| {
                    b.words(&[0, 0]);
                    b.bytes(b"vide");
                    b.words(&[0; 3]);
                    b.bytes(b"TimeGem\0");
                });
                b.atom(b"minf", |b| {
                    b.atom(b"vmhd", |b| b.words(&[1, 0, 0]));
                    b.atom(b"dinf", |b| {
                        b.atom(b"dref", |b| {
                            b.words(&[0, 1]);
                            b.atom(b"url ", |b| b.words(&[1]));
                        })
                    });
                    b.atom(b"stbl", |b| {
                        b.atom(b"stsd", |b| {
                            b.words(&[0, 1]);
                            b.atom(b"avc1", |b| {
                                b.words(&[0, 1, 0, 0, 0, 0]);
                                b.short(clip.width as _);
                                b.short(clip.height as _);
                                b.words(&[72 << 16, 72 << 16, 0]);
                                b.short(1);
                                b.bytes(&[0; 32]);
                                b.short(24);
                                b.short(0xffff);
                                b.atom(b"avcC", |b| {
                                    b.bytes(&[1, sps[1], sps[2], sps[3], 255, 225]);
                                    b.short(sps.len() as _);
                                    b.bytes(sps);
                                    b.bytes(&[1]);
                                    b.short(pps.len() as _);
                                    b.bytes(pps);
                                });
                                b.atom(b"colr", |b| {
                                    b.bytes(b"nclx");
                                    b.short(1);
                                    b.short(1);
                                    b.short(1);
                                    b.bytes(&[0]);
                                });
                            });
                        });
                        b.atom(b"stts", |b| {
                            b.words(&[0, times.len() as _]);
                            for (count, delta) in times {
                                b.words(&[count, delta]);
                            }
                        });
                        b.atom(b"stss", |b| {
                            b.words(&[0, keys.len() as _]);
                            b.words(&keys);
                        });
                        video.tables(b, &sizes);
                    });
                });
            });
        });
        if let Some(a) = sound {
            let sizes: Vec<_> = a.packets.iter().map(|p| p.len() as u32).collect();
            sound_track(b, a, duration, &voice, &sizes);
        }
    });
    w.write_all(&index.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_incomplete_clip() {
        let mut out = io::Cursor::new(Vec::new());
        assert!(mux(&mut out, &Clip::default(), None).is_err());
        assert!(out.into_inner().is_empty());
    }
    // 生成一段 2 秒的视频，0.5 秒处有一个声音脉冲，用播放器检查声音偏移：TIMEGEM_SAVE 为输出路径。
    #[test]
    #[ignore]
    fn pulse() {
        use crate::{audio::Tape, video::Frame};
        let mut tape = Tape::new(60);
        let mut pcm = vec![0i16; 192_000];
        pcm[48_000..48_040].fill(20_000);
        tape.write(0, &pcm);
        let key = [0, 0, 1, 0x67, 66, 0, 30, 1, 0, 0, 1, 0x68, 6, 1, 0, 0, 1, 0x65, 9];
        let frames = (0..4).map(|i| Frame { time: i * SECOND / 2, key: true, data: key.into() }).collect();
        let sound = tape.snapshot(0, 2 * SECOND);
        let clip = Clip { width: 64, height: 64, fps: 30, end: 2 * SECOND, frames, sound, ..Default::default() };
        assert!(save(Path::new(&std::env::var("TIMEGEM_SAVE").unwrap()), &clip).unwrap());
    }
}

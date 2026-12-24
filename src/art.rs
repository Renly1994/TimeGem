use crate::{
    paint::{faded, Canvas, Code, Jewel, Painter, Sigil, WallImage, TURN},
    video::{Profile, SECOND},
};

pub const DURATIONS: [u32; 5] = [10, 30, 60, 300, 600];

// 配色只有三种：近黑的底、象牙白的字、时间之绿。橙色留给传送门的火花。
pub const JADE: u32 = 0x5cff8c;
const MOSS: u32 = 0x0f4a24;
const TEXT: u32 = 0xe9f0ea;
const MUTED: u32 = 0x8d9a92;
const DEAD: u32 = 0x5b665f;
const INK: u32 = 0x050807;
const WARM: u32 = 0xff9d5c;
const HAIR: u32 = 0xd8ffe4;

pub fn clock(t: i64) -> String {
    let s = t.max(0) / SECOND;
    format!("{:02}:{:02}", s / 60, s % 60)
}
pub fn ease(t: f32) -> f32 {
    let t = t.clamp(0., 1.);
    t * t * (3. - 2. * t)
}

// 绘制所需的素材，各界面共用。
#[derive(Default)]
pub struct Kit {
    jewel: Jewel,
    chips: [Jewel; 2],
    sigil: Sigil,
}

#[derive(Default)]
pub struct Dial {
    pub profile: Profile,
    pub active: bool,
    pub loading: bool,
    pub paused: bool,
    pub hovered: bool,
    pub hot: i32,
    pub open: f32,
    pub available: i64,
    // 宝石与法阵的转动时间（秒）。
    pub spin: f32,
    // 收起状态下短暂显示的提示。
    pub note: String,
    // 标签为避开屏幕边缘所做的水平偏移。
    pub shift: f32,
    // 停靠方向上屏幕边缘相对宝石的位置，(0, 0) 为没有贴边。
    pub edge: (f32, f32),
    // 被传送门吸走的进度：0 为完整显示，1 为只剩边缘的余烬。
    pub tuck: f32,
    // 火花使用的时钟（秒），与是否录制无关。
    pub time: f32,
}

const NODE: f32 = 112.;
impl Dial {
    pub fn count(&self) -> usize {
        match self.profile.seconds {
            600 => 5,
            300 => 4,
            _ => 3,
        }
    }
    pub fn button(&self, i: usize) -> (f32, f32) {
        let a = ((i as f32 - (self.count() - 1) as f32 * 0.5) * 36.).to_radians();
        (NODE * a.sin(), NODE * a.cos())
    }
    pub fn allowed(&self, i: usize) -> bool {
        i < self.count() && self.available >= if i == 0 { SECOND } else { DURATIONS[i] as i64 * SECOND }
    }
    pub fn label(&self) -> String {
        if !self.note.is_empty() {
            self.note.clone()
        } else if self.paused {
            "锁屏中，暂停录制".into()
        } else if self.loading {
            "正在启动录制".into()
        } else if self.active {
            format!("可回看 {}", clock(self.available))
        } else {
            "点击开始录制".into()
        }
    }
    fn shows_label(&self) -> bool {
        self.open < 0.1 && (!self.note.is_empty() || self.hovered || self.loading)
    }
    pub fn hit(&self, x: f32, y: f32) -> i32 {
        if self.open > 0.9 {
            for i in 0..self.count() {
                let (u, v) = self.button(i);
                if (x - u).hypot(y - v) <= 27. {
                    return 10 + i as i32;
                }
            }
        }
        let reach = if self.open > 0.3 {
            72.
        } else if self.docked() {
            52.
        } else {
            34.
        };
        if self.open == 0. && self.tuck >= 1. {
            // 藏起来之后只感应紧贴屏幕边的一小条，不挡住下面窗口的操作。
            let (ex, ey) = self.edge;
            let (along, across) = if ex != 0. { (x * ex.signum(), y) } else { (y * ey.signum(), x) };
            return (along > SNAP - SENSE && across.abs() < 30.) as i32;
        }
        (x.hypot(y) < reach) as i32
    }
    fn docked(&self) -> bool {
        self.edge != (0., 0.)
    }
}

// 宝石贴边时，中心到屏幕边缘的距离；藏起来后边缘感应条的宽度。
pub const SNAP: f32 = 36.;
const SENSE: f32 = 12.;

fn chance(n: u32) -> f32 {
    let mut x = n.wrapping_mul(0x9e37_79b1) ^ 0x5bd1_e995;
    x = (x ^ (x >> 15)).wrapping_mul(0x85eb_ca77);
    x = (x ^ (x >> 13)).wrapping_mul(0xc2b2_ae3d);
    ((x ^ (x >> 16)) & 0xffff) as f32 / 65535.
}

// 传送门的半径：旋开、停住、收拢。
fn gate(tuck: f32) -> f32 {
    let open = 1. - (1. - (tuck / 0.28).clamp(0., 1.)).powi(3);
    40. * open * (1. - ((tuck - 0.74) / 0.26).clamp(0., 1.).powi(2))
}
// 门内的幽暗，以及被卷向中心的绿色碎光。
fn abyss(p: &Painter, d: &Dial) {
    let r = gate(d.tuck);
    if r < 1. {
        return;
    }
    p.dot(0., 0., r, faded(0x0a0503, 0.80));
    p.glow(0., 0., r, faded(0x3a1605, 0.9));
    let pull = ((d.tuck - 0.2) / 0.2).clamp(0., 1.) * (1. - ((d.tuck - 0.7) / 0.15).clamp(0., 1.));
    for i in 0..26 {
        let age = (d.time * (1.3 + chance(i * 5) * 0.9) + chance(i * 5 + 1)).fract();
        let a = chance(i * 5 + 2) * std::f32::consts::TAU + age * age * 4.5;
        let at = |k: f32, a: f32| (r * 0.92 * k * a.cos(), r * 0.92 * k * a.sin());
        let ((x, y), (u, v)) = (at(1. - age, a), at((1.1 - age).min(1.), a - 0.22));
        p.line(u, v, x, y, 1.1, faded(JADE, pull * 0.75 * (age * 5.).min(1.)));
    }
}
// 门缘：明灭不定的火线，以及沿切线甩出、受重力下坠的火花。
fn embers(p: &Painter, d: &Dial) {
    let r = gate(d.tuck);
    if r < 0.8 {
        return;
    }
    let t = d.time;
    p.ring(0., 0., r, 8., faded(0xff6a14, 0.14));
    p.ring(0., 0., r, 4., faded(0xff7a1c, 0.30));
    const N: u32 = 44;
    let node = |i: u32| {
        let a = (i % N) as f32 / N as f32 * std::f32::consts::TAU + t * 5.5;
        let k = r + (chance(i % N + 400 + (t * 24.) as u32 * 53) - 0.5) * 1.5;
        (k * a.cos(), k * a.sin())
    };
    for i in 0..N {
        let ((x, y), (u, v)) = (node(i), node(i + 1));
        let heat = 0.5 + 0.5 * (i as f32 * 0.9 + t * 13.).sin();
        p.line(x, y, u, v, 1.4 + heat, faded(if heat > 0.55 { 0xffe0a0 } else { 0xff9a3a }, 0.75 + 0.25 * heat));
    }
    for i in 0..120u32 {
        let life = 0.22 + chance(i * 7) * 0.38;
        let cycle = t / life + chance(i * 7 + 1);
        let (lap, age) = (cycle as u32, cycle.fract());
        let seed = i * 131 + lap * 977;
        let a = chance(seed) * std::f32::consts::TAU + (t - age * life) * 5.5;
        let (dx, dy) = (a.cos(), a.sin());
        let reach = (22. + 75. * chance(seed + 1).powi(2)) * (r / 40.).max(0.35);
        let out = chance(seed + 2) * 0.8 - 0.1;
        let (vx, vy) = ((-dy + dx * out) * reach, (dx + dy * out) * reach);
        let s = age * life;
        let (x, y) = (dx * r + vx * s, dy * r + vy * s + 70. * s * s);
        let k = 0.035 + 0.03 * (1. - age);
        let tone = if age < 0.25 { 0xffe9b8 } else if age < 0.6 { 0xffa040 } else { 0xd0480e };
        p.line(x - vx * k, y - (vy + 140. * s) * k, x, y, 1.5 - 0.7 * age, faded(tone, 1. - age * age));
    }
}
// 门关上之后留在屏幕边的一点余烬，提示宝石藏在这里。
fn remnant(p: &Painter, d: &Dial) {
    let a = ((d.tuck - 0.86) / 0.14).clamp(0., 1.);
    if a < 0.01 || !d.docked() {
        return;
    }
    let (ex, ey) = d.edge;
    let (x, y) = (ex - ex.signum() * 1.5 * (ex != 0.) as i32 as f32, ey - ey.signum() * 1.5 * (ey != 0.) as i32 as f32);
    let (u, v) = if ex != 0. { (0., 1.) } else { (1., 0.) };
    p.glow(x, y, 15., faded(0xff7a1c, a * 0.55));
    p.line(x - u * 11., y - v * 11., x + u * 11., y + v * 11., 2.2, faded(0xff9a3a, a * 0.9));
    p.line(x - u * 5., y - v * 5., x + u * 5., y + v * 5., 1.6, faded(0xffedc4, a));
}

// 画布在展开与收起时的尺寸。宝石中心位于 (0, 0)。
pub const OPEN_EXTENT: (f32, f32, f32) = (166., 162., 190.);
pub fn extent(d: &Dial) -> (f32, f32, f32) {
    if d.open > 0. {
        OPEN_EXTENT
    } else {
        ((label_width(&d.label()) * 0.5 + d.shift.abs() + 12.).max(66.), 62., 84.)
    }
}
pub fn label_width(s: &str) -> f32 {
    26. + s.chars().map(|c| if c.is_ascii() { 6.8 } else { 12.2 }).sum::<f32>()
}

// 显卡版本的画布，宽高以设计单位计。宝石展开与收起时都在这个范围内，窗口不必跟着变化。
pub const STAGE: (f32, f32) = (460., OPEN_EXTENT.1 + OPEN_EXTENT.2);

// 法阵的半径与三层转角。展开时急转，随后减速漂移。
fn wheel(d: &Dial, t: f32) -> (f32, [f32; 3]) {
    let s = d.spin;
    let wind = (1. - t) * 2.4;
    (130. * (0.55 + 0.45 * t), [s * 0.16 - wind, -s * 0.10 + wind, s * 0.22 - wind])
}
fn mist(p: &Painter, t: f32) {
    if t > 0.01 {
        // 墨色薄雾托底，法阵在白色窗口上也看得清。
        p.glow(0., 0., 162., faded(INK, t));
        p.dot(0., 0., 133. * (0.6 + 0.4 * t), faded(INK, 0.88 * t));
    }
}
// 显卡版本：所有图层按顺序画在同一个画笔上。
pub fn charm_on(p: &Painter, kit: &mut Kit, d: &Dial) {
    let t = ease(d.open);
    mist(p, t);
    if t > 0.01 {
        let (r, spin) = wheel(d, t);
        p.sigil(r, spin, t * 0.95);
    }
    body(p, kit, d, t);
}
pub fn charm(canvas: &mut Canvas, kit: &mut Kit, d: &Dial, scale: f32) {
    let t = ease(d.open);
    let (half, top, bottom) = extent(d);
    let w = (half * scale).ceil() as i32 * 2;
    let h = ((top + bottom) * scale).ceil() as i32;
    let at = (w as f32 * 0.5, top * scale);
    canvas.paint(w, h, at, scale, |p| mist(p, t));
    if t > 0.01 {
        let (r, spin) = wheel(d, t);
        kit.sigil.draw(canvas, at, r * scale, spin, t * 0.95, [0, 0, w, h], 0.);
    }
    canvas.over(at, scale, |p| {
        sense(p, d);
        body(p, kit, d, t);
    });
}
// 接收鼠标的范围，肉眼不可见。显卡版本单独用一个窗口承载。
pub fn sense(p: &Painter, d: &Dial) {
    if d.docked() && d.open == 0. {
        // 几乎透明的感应区，鼠标贴到屏幕边也能唤出宝石。
        if d.tuck < 1. {
            p.dot(0., 0., 52., 0x02000000);
        } else {
            let (x, y) = (d.edge.0 - d.edge.0.signum() * SENSE * 0.5, d.edge.1 - d.edge.1.signum() * SENSE * 0.5);
            let (w, h) = if d.edge.0 != 0. { (SENSE, 60.) } else { (60., SENSE) };
            let (x, y) = if d.edge.0 != 0. { (x, 0.) } else { (0., y) };
            p.fill_round(x - w * 0.5, y - h * 0.5, w, h, 2., 0x02000000);
        }
    }
}
fn body(p: &Painter, kit: &mut Kit, d: &Dial, t: f32) {
    abyss(p, d);
    // 吸入：先微微一颤，随后加速旋转、拉长、缩向门心。
    let sunk = ((d.tuck - 0.22) / 0.50).clamp(0., 1.);
    let size = 1. - sunk.powf(1.8);
    let aura = (1. - d.tuck * 2.5).clamp(0., 1.);
    choices(p, d, t);
    let lit = d.active || d.loading;
    let beat = 0.5 + 0.5 * (d.spin * 1.6).sin();
    let r = 38. + if d.hovered { 2. * (1. - t) } else { 0. } + t * 6.;
    p.glow(1., 5., 34., faded(0, 0.30 * aura));
    if lit {
        let a = 0.20 + 0.10 * beat + if d.hovered { 0.12 } else { 0. };
        p.glow(0., 0., 44. + t * 10., faded(0x1fdc5c, a * aura));
    }
    let frame = (d.spin / 11. * TURN as f32) as usize;
    if size > 0.02 {
        p.turned(0., 0., sunk * sunk * 420., size * (1. - 0.45 * sunk), size * (1. + 0.35 * sunk), |p| {
            kit.jewel.draw(p, frame, lit, 0., 0., r);
        });
    }
    // 两枚崩落的残片浮在主体两侧，随时间轻轻起伏。
    for (i, (x, y, f, grain)) in [(23., -9., 30usize, 9.), (-19., 14., 70, 6.5)].into_iter().enumerate() {
        let a = d.spin * (0.8 - i as f32 * 0.2) + i as f32 * 2.4;
        let (x, y) = (x + a.cos() * 1.2, y + a.sin() * 2.6);
        // 残片更轻，先一步沿螺旋线被卷进去。
        let k = ((d.tuck - 0.14 - i as f32 * 0.05) / 0.42).clamp(0., 1.);
        let (sin, cos) = (k * k * 5.).sin_cos();
        let keep = 1. - k * k;
        if keep > 0.03 {
            kit.chips[i].draw(p, f, lit, (x * cos - y * sin) * keep, (x * sin + y * cos) * keep, grain * keep);
        }
    }
    embers(p, d);
    if d.open == 0. {
        remnant(p, d);
    }
    if d.shows_label() {
        let label = d.label();
        let width = label_width(&label);
        p.plate(d.shift - width * 0.5, 44., width, 26., 13., 1.);
        p.text(&label, d.shift, 57., 12., faded(TEXT, 1.), false);
    }
}

fn choices(p: &Painter, d: &Dial, t: f32) {
    if !d.active || d.open < 0.2 {
        return;
    }
    for (i, &n) in DURATIONS.iter().enumerate().take(d.count()) {
        let f = ((d.open - 0.25 - i as f32 * 0.07) * 2.6).clamp(0., 1.);
        let (x, y) = d.button(i);
        let (x, y) = (x * (0.6 + 0.4 * t), y * (0.6 + 0.4 * t));
        let can = d.allowed(i);
        let hot = can && d.hot == 10 + i as i32;
        let r = if hot { 27. } else { 25. } * (0.6 + 0.4 * f);
        if hot {
            p.glow(x, y, r + 20., faded(0x2bf070, f * 0.55));
        }
        p.dot(x, y, r, faded(if hot { MOSS } else { 0x080d0a }, f * 0.97));
        let edge = if hot { 1. } else if can { 0.6 } else { 0.16 };
        p.ring(x, y, r, if hot { 1.6 } else { 1. }, faded(JADE, f * edge));
        let n = if i == 0 && can { n.min((d.available / SECOND) as u32) } else { n };
        let (big, unit) = if n < 60 { (n, "秒") } else { (n / 60, "分钟") };
        p.text(&big.to_string(), x, y - 5., 17., faded(if can { TEXT } else { DEAD }, f), true);
        p.text(unit, x, y + 11., 10., faded(if can { 0xa9d9b8 } else { DEAD }, f), false);
    }
    let f = ((d.open - 0.6) * 2.5).clamp(0., 1.);
    let label = format!("选择回看多久 · 已录 {}", clock(d.available));
    let w = label_width(&label);
    p.fill_round(-w * 0.5, 148., w, 25., 12.5, faded(0x0b0f0d, f * 0.9));
    p.text(&label, 0., 160., 12., faded(0xc7d4cb, f), false);
}

pub fn save_notice(c: &mut Canvas, kit: &mut Kit, scale: f32, text: &str, warning: bool) {
    let w = label_width(text) * 1.1 + 36.;
    let size = |v: f32| ((v + 2. * EDGE) * scale).ceil() as i32;
    c.paint(size(w), size(42.), (EDGE * scale, EDGE * scale), scale, |p| {
        p.plate(0., 0., w, 42., 12., 1.);
        kit.jewel.draw(p, 0, true, 22., 21., 18.);
        p.left(text, 42., 21., w - 48., 13., faded(if warning { WARM } else { TEXT }, 1.), true);
    });
}

// ───────────── 右键菜单 ─────────────

pub struct Entry {
    // 0 为分隔线。
    pub id: usize,
    pub text: String,
    pub hint: String,
    pub enabled: bool,
}
impl Entry {
    fn height(&self) -> f32 {
        if self.id == 0 {
            11.
        } else {
            ROW
        }
    }
}
pub const EDGE: f32 = 18.;
pub const MENU_W: f32 = 252.;
const MENU_HEAD: f32 = 84.;
// 性能读数一行的上缘。
const MENU_STAT: f32 = 58.;
const ROW: f32 = 36.;

pub fn menu_height(entries: &[Entry]) -> f32 {
    MENU_HEAD + 12. + entries.iter().map(Entry::height).sum::<f32>()
}
pub fn menu_hit(entries: &[Entry], x: f32, y: f32) -> usize {
    let mut top = EDGE + MENU_HEAD + 6.;
    for e in entries {
        if (top..top + e.height()).contains(&y) && (EDGE..EDGE + MENU_W).contains(&x) {
            return if e.enabled { e.id } else { 0 };
        }
        top += e.height();
    }
    0
}

struct Crest {
    at: (f32, f32),
    r: f32,
    w: f32,
    h: f32,
    lit: bool,
    spin: f32,
}
// 面板共有的页眉：一枚宝石，身后透出半轮缓慢转动的法阵。
fn crest(c: &mut Canvas, kit: &mut Kit, scale: f32, l: &Crest) {
    let s = l.spin;
    let clip = [EDGE + 1., EDGE + 1., EDGE + l.w - 1., EDGE + l.h].map(|v| (v * scale) as i32);
    let centre = ((EDGE + l.at.0) * scale, (EDGE + l.at.1) * scale);
    let gain = if l.lit { 0.62 } else { 0.2 };
    kit.sigil.draw(c, centre, l.r * scale, [s * 0.15, -s * 0.1, s * 0.2], gain, clip, 12. * scale);
    c.over((EDGE * scale, EDGE * scale), scale, |p| {
        let (x, y) = l.at;
        p.glow(x, y, l.r * 0.42, faded(0x07100b, 0.85));
        if l.lit {
            p.glow(x, y, 30., faded(0x1fdc5c, 0.35));
        }
        kit.jewel.draw(p, (s / 11. * TURN as f32) as usize, l.lit, x, y, 27.);
    });
}

pub struct Look<'a> {
    pub title: &'a str,
    pub status: &'a str,
    // 性能读数，录制时显示。
    pub stats: &'a str,
    pub lit: bool,
    pub spin: f32,
}
pub fn menu(c: &mut Canvas, kit: &mut Kit, scale: f32, entries: &[Entry], hot: usize, l: &Look) {
    let h = menu_height(entries);
    let size = |v: f32| ((v + 2. * EDGE) * scale).ceil() as i32;
    let o = (EDGE * scale, EDGE * scale);
    c.paint(size(MENU_W), size(h), o, scale, |p| p.plate(0., 0., MENU_W, h, 12., 1.));
    crest(c, kit, scale, &Crest { at: (MENU_W - 38., 29.), r: 70., w: MENU_W, h: MENU_STAT, lit: l.lit, spin: l.spin });
    c.over(o, scale, |p| {
        p.left(l.title, 18., 21., 150., 14., faded(TEXT, 1.), true);
        p.left(l.status, 18., 41., 170., 11.5, faded(if l.lit { 0x9fe8b6 } else { MUTED }, 1.), false);
        p.line(1., MENU_STAT, MENU_W - 1., MENU_STAT, 1., faded(HAIR, 0.08));
        let stats = if l.stats.is_empty() { "录制时在这里显示帧率与占用" } else { l.stats };
        p.left(stats, 18., 71., MENU_W - 30., 11., faded(MUTED, 1.), false);
        p.line(1., MENU_HEAD, MENU_W - 1., MENU_HEAD, 1., faded(HAIR, 0.08));
        let mut y = MENU_HEAD + 6.;
        for e in entries {
            if e.id == 0 {
                p.line(18., y + 5.5, MENU_W - 18., y + 5.5, 1., faded(HAIR, 0.08));
            } else {
                let mid = y + ROW * 0.5;
                if hot == e.id {
                    p.fill_round(6., y + 1., MENU_W - 12., ROW - 2., 8., faded(JADE, 0.11));
                    p.fill_round(6., y + 10., 2.5, ROW - 20., 1.2, faded(JADE, 1.));
                }
                p.left(&e.text, 18., mid, 170., 13., faded(if e.enabled { TEXT } else { DEAD }, 1.), false);
                p.right(&e.hint, MENU_W - 18., mid, 120., 11., faded(MUTED, 1.));
            }
            y += e.height();
        }
    });
}

// ───────────── 设置页 ─────────────

pub struct Form<'a> {
    pub folder: &'a str,
    pub profile: Profile,
    pub dock: u8,
    pub login: bool,
    pub visible: bool,
    pub sound: bool,
    pub update: bool,
    pub direct_save: bool,
    pub rewind: u8,
    pub key: &'a str,
    pub listening: bool,
    // 首次打开：按钮写“开始录制”；之后进入设置则是“完成”。
    pub first: bool,
    pub notice: &'a str,
    pub hot: i32,
}
pub const FORM_W: f32 = 460.;
pub const FORM_H: f32 = 694.;
// 底部按钮的上缘。
const FOOT: f32 = 630.;
const FIELD: f32 = 122.;
const SEG: (f32, f32) = (134., 302.);
pub const BROWSE: i32 = 1;
pub const DONE: i32 = 2;
pub const CLOSE: i32 = 3;
pub const LOGIN: i32 = 4;
pub const VISIBLE: i32 = 5;
pub const SOUND: i32 = 6;
pub const HOTKEY: i32 = 7;
pub const UPDATE: i32 = 8;
pub const ABOUT: i32 = 9;
pub const SHOP: i32 = 40;
pub const DIRECT_SAVE: i32 = 41;
pub const SUPPORTERS: i32 = 42;
pub const SECONDS: i32 = 10;
pub const QUALITY: i32 = 20;
pub const DOCK: i32 = 30;
pub const REWIND: i32 = 50;
// (选项组编号, 竖直中心, 名称, 选项)
const ROWS: [(i32, f32, &str, &[&str]); 4] = [
    (SECONDS, 208., "保留时长", &["最近 1 分钟", "5 分钟", "10 分钟"]),
    (QUALITY, 256., "画质", &["省电 720p", "1080p", "1080p60", "1440p60"]),
    (DOCK, 318., "悬浮宝石", &["贴边隐藏", "常驻显示", "不显示"]),
    (REWIND, 366., "倒流动画", &["完整", "快速", "直接播放"]),
];

const SWITCHES: [(i32, f32, &str); 5] = [
    (DIRECT_SAVE, 456., "快捷键直存"),
    (SOUND, 493., "录制电脑声音"),
    (LOGIN, 530., "开机自动启动"),
    (VISIBLE, 567., "远程、截屏时可见"),
    (UPDATE, 604., "自动更新"),
];

pub fn form_hit(x: f32, y: f32) -> i32 {
    let (x, y) = (x - EDGE, y - EDGE);
    for (group, cy, _, options) in ROWS {
        if (cy - 17.0..cy + 17.).contains(&y) && (SEG.0..SEG.0 + SEG.1).contains(&x) {
            return group + ((x - SEG.0) / (SEG.1 / options.len() as f32)) as i32;
        }
    }
    let inside = |l: f32, t: f32, r: f32, b: f32| (l..r).contains(&x) && (t..b).contains(&y);
    if inside(24., FIELD, FORM_W - 24., FIELD + 42.) {
        BROWSE
    } else if inside(SEG.0, 397., SEG.0 + SEG.1, 431.) {
        HOTKEY
    } else if let Some(&(id, _, _)) = SWITCHES.iter().find(|(_, y, _)| inside(380., y - 17., 440., y + 17.)) {
        id
    } else if inside(24., FOOT, 114., FOOT + 42.) {
        ABOUT
    } else if inside(124., FOOT, FORM_W - 24., FOOT + 42.) {
        DONE
    } else if inside(FORM_W - 44., 8., FORM_W - 8., 44.) {
        CLOSE
    } else {
        0
    }
}
// 关于页与设置页同样大小，在同一个窗口里切换。
pub fn about_hit(x: f32, y: f32) -> i32 {
    let (x, y) = (x - EDGE, y - EDGE);
    let inside = |l: f32, t: f32, r: f32, b: f32| (l..r).contains(&x) && (t..b).contains(&y);
    if inside(24., FOOT, FORM_W - 24., FOOT + 42.) {
        ABOUT
    } else if inside(FORM_W - 136., 108., FORM_W - 24., 140.) {
        SUPPORTERS
    } else if inside(24., 440., FORM_W - 24., 518.) {
        SHOP
    } else if inside(FORM_W - 44., 8., FORM_W - 8., 44.) {
        CLOSE
    } else {
        0
    }
}
pub fn about(c: &mut Canvas, kit: &mut Kit, pay: &mut [Code; 2], scale: f32, hot: i32, spin: f32) {
    let size = |v: f32| ((v + 2. * EDGE) * scale).ceil() as i32;
    let o = (EDGE * scale, EDGE * scale);
    c.paint(size(FORM_W), size(FORM_H), o, scale, |p| p.plate(0., 0., FORM_W, FORM_H, 14., 1.));
    crest(c, kit, scale, &Crest { at: (62., 48.), r: 116., w: FORM_W, h: 92., lit: true, spin });
    c.over(o, scale, |p| {
        p.left("关于时间宝石", 190., 36., 220., 18., faded(TEXT, 1.), true);
        p.left(concat!("v", env!("CARGO_PKG_VERSION"), " · 小唐制作"), 190., 61., 250., 12., faded(MUTED, 1.), false);
        cross(p, hot);
        p.line(1., 92., FORM_W - 1., 92., 1., faded(HAIR, 0.08));

        p.left("请小唐喝杯咖啡", 24., 124., 300., 16., faded(TEXT, 1.), true);
        p.left("完全自愿，不影响任何功能，感谢每一份支持", 24., 149., 400., 12., faded(MUTED, 1.), false);
        p.text("查看感谢墙 →", FORM_W - 80., 124., 13., faded(JADE, if hot == SUPPORTERS { 1. } else { 0.85 }), true);
        let codes = [
            ("微信支付", 0x35c765, include_bytes!("../assets/pay_wechat.webp").as_slice()),
            ("支付宝", 0x5aa2ff, include_bytes!("../assets/pay_alipay.webp").as_slice()),
        ];
        for (i, (name, tone, webp)) in codes.into_iter().enumerate() {
            let x = 24. + 212. * i as f32;
            p.fill_round(x, 172., 200., 200., 12., faded(0xffffff, 1.));
            pay[i].draw(p, webp, x + 8., 180., 184.);
            p.text(name, x + 100., 392., 13., faded(tone, 1.), true);
        }

        // 友情赞助：整张卡片都可以点。
        let on = hot == SHOP;
        p.fill_round(24., 440., FORM_W - 48., 78., 10., faded(0xffffff, if on { 0.08 } else { 0.05 }));
        p.fill_round(40., 457., 44., 44., 12., faded(MOSS, 1.));
        p.glow(62., 479., 21., faded(JADE, 0.22));
        p.round_rect(40.5, 457.5, 43., 43., 12., 1., faded(JADE, 0.45));
        p.text("AI", 59., 478., 18., faded(TEXT, 1.), true);
        p.line(49., 493., 63., 493., 2., faded(JADE, 0.8));
        p.line(68., 493., 75., 493., 2., faded(JADE, 0.8));
        let star = [(74., 460.5), (75.5, 466.), (81., 467.5), (75.5, 469.), (74., 474.5), (72.5, 469.), (67., 467.5), (72.5, 466.)];
        p.polygon(&star, faded(0xc9ffd9, 1.));
        p.left("AI 会员订阅自助充值小站", 96., 469., 230., 14., faded(TEXT, 1.), true);
        p.left("低价代充，友情赞助", 96., 492., 230., 12., faded(MUTED, 1.), false);
        p.fill_round(FORM_W - 130., 463., 92., 32., 8., faded(0x1d6a38, if on { 1. } else { 0.7 }));
        p.text("进入店铺 ↗", FORM_W - 84., 479., 12.5, faded(TEXT, 1.), false);

        p.fill_round(24., FOOT, FORM_W - 48., 42., 10., faded(0xffffff, if hot == ABOUT { 0.14 } else { 0.08 }));
        p.text("返回设置", FORM_W * 0.5, FOOT + 21., 14., faded(TEXT, 1.), true);
    });
}
pub const WALL_W: f32 = FORM_W - 48.;
pub const WALL_H: f32 = 542.;
pub const PREVIOUS: i32 = 43;
pub const NEXT: i32 = 44;
const WALL_BUTTONS: [(i32, f32, f32, &str); 3] = [
    (ABOUT, 24., 204., "返回关于"),
    (PREVIOUS, 244., 92., "上一页"),
    (NEXT, 344., 92., "下一页"),
];

pub fn wall_hit(x: f32, y: f32) -> i32 {
    let (x, y) = (x - EDGE, y - EDGE);
    if (FOOT..FOOT + 42.).contains(&y) {
        for (id, left, width, _) in WALL_BUTTONS {
            if (left..left + width).contains(&x) { return id; }
        }
    }
    if (FORM_W - 44.0..FORM_W - 8.0).contains(&x) && (8.0..44.0).contains(&y) { CLOSE } else { 0 }
}

pub fn wall(c: &mut Canvas, scale: f32, hot: i32, image: Option<&WallImage>, scroll: f32, status: &str) {
    let size = |v: f32| ((v + 2. * EDGE) * scale).ceil() as i32;
    c.paint(size(FORM_W), size(FORM_H), (EDGE * scale, EDGE * scale), scale, |p| {
        p.plate(0., 0., FORM_W, FORM_H, 14., 1.);
        p.left("感谢墙", 24., 30., 160., 19., faded(TEXT, 1.), true);
        p.left("小唐的几款软件共用这面墙，按累计支持排序", 24., 56., 300., 12., faded(MUTED, 1.), false);
        p.right(status, FORM_W - 24., 56., 104., 12., faded(JADE, 0.9));
        cross(p, hot);
        let mut end = 0.;
        if let Some(pic) = image {
            pic.draw(p, 24., 78., WALL_W, WALL_H, scroll);
            let height = pic.height(WALL_W);
            end = (height - WALL_H).max(0.);
            if end > 0. {
                let ratio = WALL_H / height;
                p.fill_round(445., 78., 3., WALL_H, 1.5, faded(HAIR, 0.1));
                p.fill_round(445., 78. + scroll * ratio, 3., WALL_H * ratio, 1.5, faded(JADE, 0.72));
            }
        }
        for (id, x, w, label) in WALL_BUTTONS {
            let enabled = match id { PREVIOUS => scroll > 0., NEXT => scroll < end, _ => true };
            p.fill_round(x, FOOT, w, 42., 10., faded(0xffffff, if enabled && hot == id { 0.14 } else { 0.07 }));
            p.text(label, x + w * 0.5, FOOT + 21., 14., faded(if enabled { TEXT } else { DEAD }, 1.), true);
        }
    });
}
fn cross(p: &Painter, hot: i32) {
    let tone = faded(if hot == CLOSE { TEXT } else { MUTED }, 1.);
    let x = FORM_W - 26.;
    p.line(x - 5., 21., x + 5., 31., 1.4, tone);
    p.line(x + 5., 21., x - 5., 31., 1.4, tone);
}
pub fn form(c: &mut Canvas, kit: &mut Kit, scale: f32, f: &Form, spin: f32) {
    let size = |v: f32| ((v + 2. * EDGE) * scale).ceil() as i32;
    let o = (EDGE * scale, EDGE * scale);
    c.paint(size(FORM_W), size(FORM_H), o, scale, |p| p.plate(0., 0., FORM_W, FORM_H, 14., 1.));
    crest(c, kit, scale, &Crest { at: (62., 48.), r: 116., w: FORM_W, h: 92., lit: true, spin });
    c.over(o, scale, |p| {
        let quiet = f.notice.is_empty();
        p.left(if f.first { "先选录像保存在哪里" } else { "设置" }, 190., 36., 220., 18., faded(TEXT, 1.), true);
        let sub = if quiet { "回放暂存在内存中，保存后才写入文件夹" } else { f.notice };
        p.left(sub, 190., 61., 250., 12., faded(if quiet { MUTED } else { WARM }, 1.), false);
        cross(p, f.hot);
        p.line(1., 92., FORM_W - 1., 92., 1., faded(HAIR, 0.08));

        // 保存位置是最重要的一项，单独占一整行。
        let hot = f.hot == BROWSE;
        p.left("保存位置", 24., 109., 200., 11.5, faded(MUTED, 1.), false);
        p.fill_round(24., FIELD, FORM_W - 48., 42., 9., faded(0xffffff, if hot { 0.08 } else { 0.05 }));
        p.round_rect(24.5, FIELD + 0.5, FORM_W - 49., 41., 9., 1., faded(JADE, if hot { 0.6 } else { 0.28 }));
        p.left(f.folder, 38., FIELD + 21., 300., 13., faded(TEXT, 1.), false);
        p.line(350., FIELD + 11., 350., FIELD + 31., 1., faded(HAIR, 0.12));
        p.text("更改", 393., FIELD + 21., 13., faded(JADE, if hot { 1. } else { 0.85 }), true);

        for (group, cy, name, options) in ROWS {
            p.left(name, 24., cy, 100., 13., faded(0xc4d0c8, 1.), false);
            p.fill_round(SEG.0, cy - 17., SEG.1, 34., 9., faded(0xffffff, 0.05));
            let chosen = match group {
                SECONDS => [60, 300, 600].iter().position(|&n| n == f.profile.seconds).unwrap_or(0),
                QUALITY => [1, 0, 2, 3].iter().position(|&n| n == f.profile.quality).unwrap_or(1),
                REWIND => f.rewind as usize,
                _ => [1, 0, 2].iter().position(|&n| n == f.dock).unwrap_or(0),
            };
            let w = SEG.1 / options.len() as f32;
            for (i, label) in options.iter().enumerate() {
                let x = SEG.0 + w * i as f32;
                if i == chosen {
                    p.fill_round(x + 3., cy - 14., w - 6., 28., 7., faded(0x1d6a38, 0.9));
                }
                let tone = if i == chosen || f.hot == group + i as i32 { TEXT } else { MUTED };
                p.text(label, x + w * 0.5, cy, 12., faded(tone, 1.), i == chosen);
            }
        }
        let size = f.profile.estimate() >> 20;
        let size = if size < 100 { size.max(10) / 10 * 10 } else { size / 50 * 50 };
        let note = format!("画面复杂时，回放缓存约 {size} MB；日常办公更少");
        p.left(&note, SEG.0 + 4., 283., SEG.1, 11., faded(MUTED, 1.), false);
        // 快捷键：点一下，再按下想用的组合键。
        let hot = f.hot == HOTKEY || f.listening;
        p.left(if f.direct_save { "保存快捷键" } else { "回看快捷键" }, 24., 414., 100., 13., faded(0xc4d0c8, 1.), false);
        p.fill_round(SEG.0, 397., SEG.1, 34., 9., faded(0xffffff, if hot { 0.08 } else { 0.05 }));
        if f.listening {
            p.round_rect(SEG.0 + 0.5, 397.5, SEG.1 - 1., 33., 9., 1., faded(JADE, 0.7));
        }
        p.left(f.key, SEG.0 + 14., 414., 210., 12.5, faded(if f.listening { JADE } else { TEXT }, 1.), !f.listening);
        p.right(if f.listening { "Esc 取消" } else { "点击修改" }, SEG.0 + SEG.1 - 14., 414., 70., 11.5, faded(MUTED, 1.));
        let hint = format!("按键保存最近 {} 分钟，不打开回看", f.profile.seconds / 60);
        for (id, y, name) in SWITCHES {
            let (on, detail) = match id {
                DIRECT_SAVE => (f.direct_save, hint.as_str()),
                SOUND => (f.sound, ""),
                LOGIN => (f.login, ""),
                VISIBLE => (f.visible, "打开后宝石也会录进视频里"),
                UPDATE => (f.update, concat!("当前 v", env!("CARGO_PKG_VERSION"))),
                _ => unreachable!(),
            };
            p.left(name, 24., y, 130., 13., faded(0xc4d0c8, 1.), false);
            if !detail.is_empty() {
                p.left(detail, 160., y, 220., 11.5, faded(MUTED, 1.), false);
            }
            let track = if on { faded(0x25a552, 1.) } else { faded(0xffffff, 0.13) };
            p.fill_round(394., y - 11., 42., 22., 11., track);
            p.dot(if on { 425. } else { 405. }, y, 8., faded(TEXT, 1.));
        }

        p.fill_round(24., FOOT, 90., 42., 10., faded(0xffffff, if f.hot == ABOUT { 0.14 } else { 0.08 }));
        p.text("关于", 69., FOOT + 21., 14., faded(TEXT, 1.), false);
        p.fill_round(124., FOOT, FORM_W - 148., 42., 10., faded(if f.hot == DONE { 0x3bd56d } else { 0x2bb95a }, 1.));
        p.text(if f.first { "开始录制" } else { "完成" }, 280., FOOT + 21., 14., faded(0x03150a, 1.), true);
    });
}

// ───────────── 回看控制条 ─────────────

pub const BAR_W: f32 = 800.;
pub const BAR_H: f32 = 76.;
pub const TRACK: (f32, f32) = (120., 518.);
const MID: f32 = 34.;

pub const PLAY: i32 = 1;
pub const SCRUB: i32 = 2;
pub const SAVE: i32 = 3;
pub const SHUT: i32 = 4;
pub const SHOW: i32 = 6;
pub const SPEED: i32 = 7;
pub const COPY: i32 = 9;
pub const FROM: i32 = 10;
pub const TO: i32 = 11;

pub struct Bar<'a> {
    pub position: i64,
    pub total: i64,
    pub paused: bool,
    pub rewinding: bool,
    pub hot: i32,
    pub tip: &'a str,
    // 提示右侧显示“打开文件夹”。
    pub link: bool,
    pub alpha: f32,
    pub speed: f64,
    // 要保存的范围，以及画面突然变化的时刻，均为 0 到 1。
    pub trim: (f32, f32),
    pub marks: &'a [f32],
}
pub fn track_x(k: f32) -> f32 {
    TRACK.0 + (TRACK.1 - TRACK.0) * k.clamp(0., 1.)
}
pub fn bar_hit(x: f32, y: f32, tip: bool, link: bool, trim: (f32, f32)) -> i32 {
    if !(MID - 24.0..=MID + 24.).contains(&y) {
        return 0;
    }
    // 轨道下方的两枚小三角用来裁剪，靠得很近时取更近的一枚。
    if !tip && y > MID + 5. {
        let (a, b) = ((x - track_x(trim.0)).abs(), (x - track_x(trim.1)).abs());
        if a.min(b) <= 9. {
            let before = a == b && x < track_x(trim.0);
            return if a < b || before { FROM } else { TO };
        }
    }
    match x {
        x if (12.0..60.).contains(&x) => PLAY,
        x if link && (448.0..558.).contains(&x) => SHOW,
        x if !tip && (TRACK.0 - 8.0..=TRACK.1 + 8.).contains(&x) => SCRUB,
        x if (576.0..623.).contains(&x) => SPEED,
        x if (624.0..671.).contains(&x) => COPY,
        x if (676.0..754.).contains(&x) => SAVE,
        x if (758.0..790.).contains(&x) => SHUT,
        _ => 0,
    }
}

pub fn controls(canvas: &mut Canvas, scale: f32, b: &Bar) {
    let a = b.alpha;
    canvas.paint((BAR_W * scale).ceil() as i32, (BAR_H * scale).ceil() as i32, (0., 0.), scale, |p| {
        p.plate(16., MID - 25., BAR_W - 32., 50., 14., a);
        let lit = |id: i32| faded(if b.hot == id { JADE } else { TEXT }, a);
        if b.rewinding {
            for x in [30., 39.] {
                p.polygon(&[(x + 8., MID - 6.5), (x, MID), (x + 8., MID + 6.5)], faded(JADE, a));
            }
        } else if b.paused {
            p.polygon(&[(33., MID - 8.), (46., MID), (33., MID + 8.)], lit(PLAY));
        } else {
            for x in [35., 43.] {
                p.line(x, MID - 6., x, MID + 6., 3., lit(PLAY));
            }
        }
        let trimmed = b.trim != (0., 1.);
        if b.tip.is_empty() {
            p.text(&clock(b.position), 88., MID, 13., faded(TEXT, a), false);
            p.text(&clock(b.total), 552., MID, 13., faded(MUTED, a), false);
            let (x0, x1) = TRACK;
            let x = track_x(b.position as f32 / b.total.max(1) as f32);
            let (from, to) = (track_x(b.trim.0), track_x(b.trim.1));
            p.line(x0, MID, x1, MID, 3., faded(0xffffff, a * if trimmed { 0.07 } else { 0.14 }));
            if trimmed && to > from {
                p.line(from, MID, to, MID, 3., faded(JADE, a * 0.30));
            }
            let begin = if trimmed { from } else { x0 };
            if x > begin {
                p.line(begin, MID, x, MID, 3., faded(0x35c765, a));
            }
            // 画面突然变化的地方，点一下就到。
            for &k in b.marks {
                let x = track_x(k);
                p.line(x, MID - 13., x, MID - 8., 2., faded(WARM, a * 0.85));
            }
            for (id, x) in [(FROM, from), (TO, to)] {
                let on = b.hot == id;
                let tone = if on || trimmed { JADE } else { MUTED };
                let d = if on { 6. } else { 5. };
                p.polygon(&[(x, MID + 7.), (x + d, MID + 7. + d * 1.7), (x - d, MID + 7. + d * 1.7)], faded(tone, a * if on || trimmed { 1. } else { 0.55 }));
            }
            let d = if b.hot == SCRUB { 9. } else { 7.5 };
            p.glow(x, MID, d * 2.4, faded(JADE, a * 0.45));
            // 游标是一小片竖直的晶体。
            let tips = [(x, MID - d), (x + d * 0.55, MID - 1.5), (x, MID + d), (x - d * 0.55, MID - 1.5)];
            p.polygon(&tips, faded(0xc9ffd9, a));
            p.polygon(&tips[..3], faded(0x43d977, a));
        } else {
            p.left(b.tip, 72., MID, if b.link { 373. } else { 488. }, 13., faded(TEXT, a), false);
            if b.link {
                p.text("打开文件夹", 503., MID, 13., faded(JADE, if b.hot == SHOW { a } else { a * 0.8 }), true);
            }
        }
        let speed = format!("{}×", b.speed);
        p.text(&speed, 600., MID, 12.5, faded(if b.hot == SPEED || b.speed != 1. { JADE } else { MUTED }, a), false);
        let on = b.hot == COPY;
        if on {
            p.fill_round(624., MID - 15., 46., 30., 8., faded(0xffffff, a * 0.08));
        }
        p.text("复制", 647., MID, 12.5, faded(if on { TEXT } else { MUTED }, a), false);
        p.fill_round(678., MID - 16., 74., 32., 9., faded(if b.hot == SAVE { 0x3bd56d } else { 0x2bb95a }, a));
        p.text(if trimmed { "存这段" } else { "保存" }, 715., MID, 13., faded(0x03150a, a), true);
        let tone = faded(if b.hot == SHUT { WARM } else { MUTED }, a);
        p.line(768., MID - 5., 778., MID + 5., 1.5, tone);
        p.line(778., MID - 5., 768., MID + 5., 1.5, tone);
    });
}

// 进度条上方的缩略图，带有时刻。返回画布中图片所占的宽高（设计单位）。
pub fn thumbnail(c: &mut Canvas, scale: f32, shot: &crate::play::Shot, time: &str) -> (f32, f32) {
    let k = 176. / shot.width.max(shot.height) as f32;
    let (w, h) = (shot.width as f32 * k, shot.height as f32 * k);
    let size = |v: f32| ((v + 2. * EDGE) * scale).ceil() as i32;
    let (bw, bh) = (w.max(60.) + 8., h + 28.);
    c.paint(size(bw), size(bh), (EDGE * scale, EDGE * scale), scale, |p| {
        p.plate(0., 0., bw, bh, 8., 1.);
        p.picture(&shot.data, shot.width, shot.height, (bw - w) * 0.5, 4., w, h);
        p.text(time, bw * 0.5, h + 16., 11.5, faded(TEXT, 1.), false);
    });
    (bw + 2. * EDGE, bh + 2. * EDGE)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn targets_follow_the_open_dial() {
        let mut d = Dial { active: true, open: 1., available: 60 * SECOND, ..Default::default() };
        for seconds in [60, 300, 600] {
            d.profile.seconds = seconds;
            for i in 0..d.count() {
                let (x, y) = d.button(i);
                assert_eq!(d.hit(x, y), 10 + i as i32);
                assert_eq!(d.allowed(i), i < 3);
            }
        }
    }
    #[test]
    fn hidden_gem_only_senses_the_screen_edge() {
        let d = Dial { edge: (-SNAP, 0.), tuck: 1., ..Default::default() };
        assert_eq!(d.hit(-SNAP + 1., 0.), 1);
        assert_eq!(d.hit(0., 0.), 0);
        let top = Dial { edge: (0., -SNAP), tuck: 1., ..Default::default() };
        assert_eq!(top.hit(10., -SNAP + 2.), 1);
        assert_eq!(top.hit(10., 0.), 0);
    }
    #[test]
    fn gate_is_closed_at_both_ends() {
        assert!(gate(0.) < 0.01 && gate(1.) < 0.01 && gate(0.5) > 39.);
    }
    #[test]
    fn bar_regions_do_not_overlap() {
        let all = (0., 1.);
        for (x, id) in [(39., PLAY), (260., SCRUB), (600., SPEED), (647., COPY), (715., SAVE), (773., SHUT)] {
            assert_eq!(bar_hit(x, MID, false, false, all), id);
        }
        assert_eq!(bar_hit(503., MID, true, true, all), SHOW);
        assert_eq!(bar_hit(200., MID, true, false, all), 0);
        assert_eq!(bar_hit(715., 72., false, false, all), 0);
        // 裁剪用的三角只在轨道下方响应，重合时两边各取一枚。
        let low = MID + 12.;
        assert_eq!([bar_hit(120., low, false, false, all), bar_hit(518., low, false, false, all)], [FROM, TO]);
        assert_eq!(bar_hit(120., MID - 5., false, false, all), SCRUB);
        assert_eq!([bar_hit(314., low, false, false, (0.5, 0.5)), bar_hit(324., low, false, false, (0.5, 0.5))], [FROM, TO]);
    }
    #[test]
    fn form_targets_match_the_drawing() {
        let at = |x: f32, y: f32| form_hit(x + EDGE, y + EDGE);
        assert_eq!(at(393., FIELD + 21.), BROWSE);
        assert_eq!(at(230., 651.), DONE);
        assert_eq!(at(69., 651.), ABOUT);
        let page = |x: f32, y: f32| about_hit(x + EDGE, y + EDGE);
        assert_eq!(page(FORM_W - 80., 124.), SUPPORTERS);
        let wall = |x: f32, y: f32| wall_hit(x + EDGE, y + EDGE);
        assert_eq!([wall(120., 651.), wall(290., 651.), wall(390., 651.)], [ABOUT, PREVIOUS, NEXT]);
        assert_eq!([wall(230., 490.), wall(434., 26.)], [0, CLOSE]);
        assert_eq!([page(69., 651.), page(300., 651.), page(230., 490.), page(120., 270.)], [ABOUT, ABOUT, SHOP, 0]);
        assert_eq!(page(FORM_W - 26., 26.), CLOSE);
        assert_eq!(at(200., 414.), HOTKEY);
        assert_eq!(at(415., 456.), DIRECT_SAVE);
        assert_eq!(at(415., 493.), SOUND);
        assert_eq!(at(415., 530.), LOGIN);
        assert_eq!(at(415., 567.), VISIBLE);
        assert_eq!(at(415., 604.), UPDATE);
        for (group, y, _, options) in ROWS {
            for i in 0..options.len() {
                let w = SEG.1 / options.len() as f32;
                assert_eq!(at(SEG.0 + w * (i as f32 + 0.5), y), group + i as i32);
            }
        }
    }
    // 生成各状态预览图：cargo test preview -- --ignored
    #[test]
    #[ignore]
    fn preview() {
        let dir = std::env::var("TIMEGEM_PREVIEW").unwrap_or_else(|_| ".".into());
        let _engine = crate::paint::Engine::new().unwrap();
        let mut kit = Kit::default();
        let mut c = Canvas::default();
        let mut d = Dial { active: true, available: 47 * SECOND, hovered: true, spin: 2., ..Default::default() };
        charm(&mut c, &mut kit, &d, 2.);
        c.bmp(&format!("{dir}/orb_on.bmp"));
        d.active = false;
        charm(&mut c, &mut kit, &d, 2.);
        c.bmp(&format!("{dir}/orb_off.bmp"));
        d.active = true;
        d.hot = 10;
        for (name, open, seconds) in [("dial_mid", 0.5, 60), ("dial", 1., 60), ("dial5", 1., 600)] {
            d.open = open;
            d.profile.seconds = seconds;
            charm(&mut c, &mut kit, &d, 2.);
            c.bmp(&format!("{dir}/{name}.bmp"));
        }
        (d.open, d.edge) = (0., (SNAP, 0.));
        for tuck in [0.1, 0.25, 0.4, 0.52, 0.62, 0.72, 0.85, 1.] {
            (d.tuck, d.time, d.hovered) = (tuck, 3. + tuck, false);
            charm(&mut c, &mut kit, &d, 2.);
            c.bmp(&format!("{dir}/tuck_{tuck:.2}.bmp"));
        }
        let entries = crate::panel::entries(true, true, "Ctrl + Alt + F8");
        let look = Look { title: "时间宝石", status: "正在录制 · 可回看 00:47", stats: "60 帧/秒 · 跳 0 帧 · CPU 0.6% · 186 MB", lit: true, spin: 2. };
        menu(&mut c, &mut kit, 2., &entries, entries[0].id, &look);
        c.bmp(&format!("{dir}/menu.bmp"));
        menu(&mut c, &mut kit, 2., &entries, entries.iter().find(|e| e.text == "设置").unwrap().id, &look);
        c.bmp(&format!("{dir}/menu_set.bmp"));
        let folder = r"D:\Videos\时间宝石";
        let f =
            Form { folder, profile: Profile::default(), dock: 1, login: false, visible: true, sound: true, update: true, direct_save: false, rewind: 0, key: "Ctrl + Alt + F8", listening: false, first: true, notice: "", hot: DONE };
        form(&mut c, &mut kit, 2., &f, 2.);
        c.bmp(&format!("{dir}/form.bmp"));
        let smooth = Profile { quality: crate::video::SMOOTH, seconds: 600 };
        form(&mut c, &mut kit, 2., &Form { profile: smooth, visible: false, first: false, ..f }, 2.);
        c.bmp(&format!("{dir}/form_set.bmp"));
        let f = Form { direct_save: true, first: false, ..f };
        form(&mut c, &mut kit, 2., &f, 2.);
        c.bmp(&format!("{dir}/direct.bmp"));
        save_notice(&mut c, &mut kit, 2., "回放已保存 · 01:00", false);
        c.bmp(&format!("{dir}/saved.bmp"));
        let pic = WallImage::decode(include_bytes!("../assets/supporters.webp")).unwrap();
        for (name, offset) in [("wall", 0.), ("wall_end", pic.height(WALL_W) - WALL_H)] {
            wall(&mut c, 1.25, 0, Some(&pic), offset, "");
            c.bmp(&format!("{dir}/{name}.bmp"));
        }
        for (scale, name) in [(1., "about1"), (1.25, "about"), (2., "about2")] {
            about(&mut c, &mut kit, &mut Default::default(), scale, 0, 2.);
            c.bmp(&format!("{dir}/{name}.bmp"));
        }
        let mut bar = Bar {
            position: 12 * SECOND,
            total: 30 * SECOND,
            paused: false,
            rewinding: false,
            hot: 2,
            tip: "",
            link: false,
            alpha: 1.,
            speed: 1.,
            trim: (0., 1.),
            marks: &[0.22, 0.7],
        };
        controls(&mut c, 2., &bar);
        c.bmp(&format!("{dir}/bar.bmp"));
        (bar.trim, bar.speed) = ((0.3, 0.8), 0.5);
        controls(&mut c, 2., &bar);
        c.bmp(&format!("{dir}/bar_trim.bmp"));
        bar.tip = r"已保存到 D:\Videos\时间宝石";
        bar.link = true;
        controls(&mut c, 2., &bar);
        c.bmp(&format!("{dir}/bar_saved.bmp"));
    }
}

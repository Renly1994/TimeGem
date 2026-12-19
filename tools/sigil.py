"""生成时间法阵的三层光线纹理（灰度强度图，着色在运行时完成）。
外环带、八角星、内环铭文各自独立旋转。用法: python tools/sigil.py [预览.png]
"""
import sys
from multiprocessing.dummy import Pool
import numpy as np
from PIL import Image
from scipy.ndimage import gaussian_filter

N = 2048
OUT = 1024
g = ((np.arange(N) + .5) / N * 2 - 1).astype('f4')
X, Y = np.meshgrid(g, g)
R = np.hypot(X, Y)
T = np.arctan2(Y, X)          # -pi..pi
rng = np.random.default_rng(5)
PX = 2 / N


def wave(seed, octaves=((3, .5), (7, .3), (17, .2), (41, .12))):
    """沿圆周的亮度起伏：能量线不是均匀的霓虹灯管。"""
    r = np.random.default_rng(seed)
    v = np.zeros_like(T)
    for k, a in octaves:
        v += a * np.sin(k * T + r.uniform(0, 6.28))
    return np.clip(.62 + v * .75, .06, 1.4)


def ring(r, w, seed, gain=1.):
    jitter = .0009 * np.sin(23 * T + seed) + .0007 * np.sin(57 * T + seed * 2)
    return gain * np.exp(-((R - r - jitter) / (w * PX)) ** 2) * wave(seed)


def arc(r, start, length, w, gain):
    """头亮尾淡的拖影弧。"""
    near = np.abs(R - r) < 4 * w * PX          # 只计算弧线附近的像素
    u = (T[near] - start) % (2 * np.pi) / length
    fade = np.clip(u * 14, 0, 1) * np.clip(1 - u, 0, 1) ** 1.4
    out = np.zeros_like(R)
    out[near] = gain * np.exp(-((R[near] - r) / (w * PX)) ** 2) * fade
    return out


def segment(a, b, w, gain=1.):
    a, b = np.array(a), np.array(b)
    d = b - a; L = np.hypot(*d); d = d / L
    px, py = X - a[0], Y - a[1]
    s = px * d[0] + py * d[1]; q = -px * d[1] + py * d[0]
    over = .02
    m = np.clip((s + over) / .02, 0, 1) * np.clip((L + over - s) / .02, 0, 1)
    glow = .62 + .38 * np.cos((s / L - .5) * 2 * np.pi)      # 交点处更亮
    return gain * np.exp(-(q / (w * PX)) ** 2) * m * (1.25 - .55 * glow)


def polar(r, a):
    return r * np.cos(a), r * np.sin(a)


def outer():
    v = ring(.955, 2.6, 1, 1.) + ring(.930, 1.5, 2, .7) + ring(.775, 2.4, 3, .95) + ring(.752, 1.3, 4, .6)
    for i in range(70):
        v += arc(rng.uniform(.785, .925), rng.uniform(0, 6.28), rng.uniform(.25, 1.5), rng.uniform(.8, 1.7), rng.uniform(.12, .6))
    # 断续刻度
    a = T * 120 / (2 * np.pi)
    tick = np.exp(-((a - np.round(a)) * R * 2 * np.pi / 120 / (1.5 * PX)) ** 2)
    sel = np.random.default_rng(9).uniform(0, 1, 121)[(np.round(a).astype(int)) % 120]
    v += tick * ((R > .968) & (R < .968 + .022 * (sel > .25) * (.5 + sel))) * .75
    return v


def star():
    v = np.zeros_like(R)
    for k in range(2):
        base = k * np.pi / 4
        for r, w, gain in ((.738, 2.5, 1.), (.700, 1.3, .55)):
            for j in range(4):
                v = np.maximum(v, segment(polar(r, base + j * np.pi / 2), polar(r, base + (j + 1) * np.pi / 2), w, gain))
    for j in range(8):
        x, y = polar(.738, j * np.pi / 4)
        v += .9 * np.exp(-((X - x) ** 2 + (Y - y) ** 2) / (.008 ** 2))
    return v + ring(.505, 1.8, 6, .8)


def glyphs():
    v = ring(.455, 2.2, 7, .9) + ring(.365, 2.0, 8, .85) + ring(.350, 1.0, 12, .5)
    count = 30
    r = np.random.default_rng(21)
    for i in range(count):
        c = 2 * np.pi * i / count
        cx, cy = polar(.410, c)
        # 局部坐标：u 沿切向，w 沿径向向外
        u = (-(X - cx) * np.sin(c) + (Y - cy) * np.cos(c)) / .030
        w = ((X - cx) * np.cos(c) + (Y - cy) * np.sin(c)) / .030
        near = (np.abs(u) < 1.4) & (np.abs(w) < 1.4)
        m = np.zeros(near.sum()); U, W = u[near], w[near]; th = .075
        def line(x0, y0, x1, y1):
            dx, dy = x1 - x0, y1 - y0; L = np.hypot(dx, dy)
            s = np.clip(((U - x0) * dx + (W - y0) * dy) / L ** 2, 0, 1)
            return np.exp(-((U - x0 - s * dx) ** 2 + (W - y0 - s * dy) ** 2) / th ** 2)
        def curve(x, y, rad, a0, a1):
            ph = (np.arctan2(W - y, U - x) - a0) % (2 * np.pi)
            return np.exp(-((np.hypot(U - x, W - y) - rad) / th) ** 2) * (ph < a1)
        parts = [line(-.6, .62, .6, .62)] if r.random() < .7 else []
        for _ in range(3):
            k = r.integers(0, 5); q = r.uniform(-.35, .35)
            if k == 0: parts.append(line(q, .62, q, -.7))
            elif k == 1: parts.append(curve(q, 0, .36, r.uniform(0, 6.28), r.uniform(2.5, 5)))
            elif k == 2: parts.append(line(-.4, q, .4, q - .4))
            elif k == 3: parts.append(curve(q * .8, -.3, .28, r.uniform(0, 6.28), 4.4))
            else: parts.append(np.exp(-((U - q) ** 2 + (W + .75) ** 2) / .012))
        for p in parts:
            m = np.maximum(m, p)
        v[near] += m * r.uniform(.45, 1.)
    for j in range(3):
        v += arc(.19 + j * .035, rng.uniform(0, 6.28), rng.uniform(2, 4.5), 1.3, .55)
    return v


def finish(v):
    """烘焙辉光，并缩小到输出尺寸。0.5 为线芯，更亮处运行时过曝成暖白。"""
    bloom = .55 * gaussian_filter(v, 4) + .9 * gaussian_filter(v, 12) + 1.1 * gaussian_filter(v, 34)
    s = N // OUT
    v = (v + bloom).reshape(OUT, s, OUT, s).mean((1, 3))
    v *= np.clip((1 - R.reshape(OUT, s, OUT, s).mean((1, 3))) / .012, 0, 1)
    return Image.fromarray((np.clip(1 - np.exp(-v * 1.25), 0, 1) * 255).astype('uint8'))


layers = Pool(3).map(lambda f: finish(f()), (outer, star, glyphs))
if len(sys.argv) > 1:
    i = np.clip(sum(np.asarray(l, float) / 255 for l in layers), 0, 1.3)[..., None]
    rgb = i * np.array([.10, .95, .28]) + np.clip(i - .45, 0, 1) ** 1.5 * np.array([1.3, .5, .7])
    Image.fromarray((np.clip(rgb + .05, 0, 1) * 255).astype('uint8')).save(sys.argv[1])
for name, l in zip(('ring', 'star', 'rune'), layers):
    l.convert('RGB').save(f'assets/{name}.webp', quality=82, method=6)

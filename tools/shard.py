"""渲染时间宝石碎片：对凸多面体做光线追踪（折射、内反射、吸收、内部辉光）。
用法: python tools/shard.py            生成 assets/shard.bin 与 assets/gem.ico
      python tools/shard.py 预览.png    只渲染三帧供检查
"""
import io, struct, sys
from multiprocessing import Pool
import numpy as np
from PIL import Image

FRAMES, SIZE, SS = 96, 208, 3


def norm(v):
    return v / np.linalg.norm(v, axis=-1, keepdims=True)


def planes():
    """细长、不对称、带崩口的碎片。"""
    rng = np.random.default_rng(11)
    out = []
    for i, a in enumerate(np.radians([4, 57, 101, 163, 214, 262, 318])):
        r = [.34, .27, .37, .26, .35, .28, .31][i]
        out.append((np.array([np.cos(a), rng.uniform(-.24, -.06), np.sin(a)]), r))
    for a, up, d in [(20, .95, .78), (98, .62, .62), (171, 1.3, .98), (243, .55, .56), (305, .85, .70)]:
        a = np.radians(a)
        out.append((np.array([np.cos(a), up, np.sin(a)]), d))
    for a, dn, d in [(50, -.42, .42), (140, -.50, .47), (222, -.36, .385), (300, -.46, .44)]:
        a = np.radians(a)
        out.append((np.array([np.cos(a), dn, np.sin(a)]), d))
    # 崩口
    out += [(np.array([.8, .55, .35]), .46), (np.array([-.7, -.30, .7]), .345), (np.array([-.5, .75, .6]), .56)]
    n = np.array([p[0] for p in out])
    length = np.linalg.norm(n, axis=1)
    return n / length[:, None], np.array([p[1] for p in out]) / length


N0, D0 = planes()


def environment(d):
    """暗室布光：左上柔光箱、右侧细长条光、底部暖色反光。"""
    x, y, z = d[..., 0], d[..., 1], d[..., 2]
    def box(c, u, w, h, soft):
        c = norm(np.array(c, float)); u = norm(np.cross(np.array(u, float), c)); v = np.cross(c, u)
        f = d @ c
        a, b = (d @ u) / np.maximum(f, 1e-3), (d @ v) / np.maximum(f, 1e-3)
        s = lambda q, k: 1 / (1 + np.exp(np.clip((np.abs(q) - k) / soft, -40, 40)))
        return np.where(f > 0, s(a, w) * s(b, h), 0)
    key = box((-.55, .75, .65), (0, 1, 0), .34, .42, .05)
    strip = box((.95, .15, .25), (0, 1, 0), .07, .8, .03)
    back = box((.3, .4, -1), (0, 1, 0), .5, .3, .10)
    low = box((-.3, -.9, .3), (0, 0, 1), .5, .25, .12)
    base = .035 + .07 * np.clip(y * .5 + .5, 0, 1)
    c = base[..., None] * np.array([.75, 1., .85])
    c = c + key[..., None] * np.array([3.0, 3.2, 3.0]) + strip[..., None] * np.array([2.2, 2.6, 2.3])
    return c + back[..., None] * np.array([.8, 1.9, 1.0]) + low[..., None] * np.array([1.1, .75, .30])


def fresnel(cosi, n1, n2):
    s2 = (n1 / n2) ** 2 * (1 - cosi ** 2)
    tir = s2 >= 1
    ct = np.sqrt(np.clip(1 - s2, 0, 1))
    rs = ((n1 * cosi - n2 * ct) / (n1 * cosi + n2 * ct + 1e-9)) ** 2
    rp = ((n1 * ct - n2 * cosi) / (n1 * ct + n2 * cosi + 1e-9)) ** 2
    return np.where(tir, 1, (rs + rp) / 2), ct


def trace(angle, size, ss, glow=1.):
    ca, sa = np.cos(angle), np.sin(angle)
    rot = np.array([[ca, 0, sa], [0, 1, 0], [-sa, 0, ca]])
    lean = np.radians(-9)
    tilt = np.array([[np.cos(lean), -np.sin(lean), 0], [np.sin(lean), np.cos(lean), 0], [0, 0, 1]])
    N = N0 @ (tilt @ rot).T
    n = size * ss
    g = ((np.arange(n) + .5) / n * 2 - 1) * 1.02
    X, Y = np.meshgrid(g, -g)
    O = np.stack([X, Y, np.full_like(X, 3.)], -1).reshape(-1, 3)
    D = np.array([0., 0., -1.])
    dn = N @ D
    t = (D0 - O @ N.T) / np.where(np.abs(dn) < 1e-9, np.where(dn < 0, -1e-9, 1e-9), dn)
    tin = np.where(dn < 0, t, -1e9); tout = np.where(dn > 0, t, 1e9)
    f = tin.argmax(1); t0 = tin.max(1); hit = t0 < tout.min(1)
    idx = np.nonzero(hit)[0]
    P = O[idx] + t0[idx, None] * D; Nn = N[f[idx]]
    d = np.broadcast_to(D, P.shape)
    cosi = -(d * Nn).sum(1)
    ior = 1.72
    F, ct = fresnel(cosi, 1., ior)
    col = F[:, None] * environment(d + 2 * cosi[:, None] * Nn)
    d = norm(d / ior + (cosi / ior - ct)[:, None] * Nn)
    w = (1 - F)[:, None] * np.ones(3)
    absorb = np.array([6.6, .85, 3.3])
    axis = tilt @ np.array([0, 1., 0])
    for _ in range(8):
        dn = d @ N.T
        t = np.where(dn > 1e-6, (D0 - P @ N.T) / np.where(dn > 1e-6, dn, 1), 1e9)
        t[t < 1e-5] = 1e9
        f = t.argmin(1); s = np.clip(t.min(1), 0, 4)[:, None]
        # 沿光线采样内部能量核心，宝石像从里面被点亮
        for k in (.2, .5, .8):
            q = P + d * s * k
            h = (q @ axis)[:, None]
            r2 = ((q - h * axis) ** 2).sum(1, keepdims=True)
            e = np.exp(-r2 / .0035) * np.exp(-((h + .05) / .34) ** 2) * 2.1 + np.exp(-r2 / .05) * np.exp(-(h / .5) ** 2) * .09
            # 斜穿晶体的细微云翳
            veil = np.exp(-((q @ np.array([.5, .35, .79]) - .05) / .018) ** 2)[:, None] * .12
            col = col + w * np.exp(-absorb * s * k) * (e + veil) * s * glow * np.array([.55, 2.6, .95])
        w = w * np.exp(-absorb * s)
        P = P + d * s; Nn = N[f]
        cosi = (d * Nn).sum(1)
        F, ct = fresnel(cosi, ior, 1.)
        out = norm(d * ior + (ct - ior * cosi)[:, None] * Nn)
        col = col + w * (1 - F)[:, None] * environment(out)
        w = w * F[:, None]
        d = d - 2 * cosi[:, None] * Nn
    img = np.zeros((n * n, 4))
    lum = col.max(1, keepdims=True)
    col = col + np.clip(lum - 1.1, 0, 3) * .22          # 过曝处向白色溢出
    col = 1 - np.exp(-col * 1.3)
    img[idx, :3] = np.clip(col, 0, 1) ** (1 / 1.55); img[idx, 3] = 1
    img = img.reshape(n, n, 4)
    # 棱线高光：法线切换处补一条极细的亮边
    face = np.full(n * n, -1); face[idx] = tin[idx].argmax(1); face = face.reshape(n, n)
    edge = np.zeros((n, n)); edge[:-1] += face[:-1] != face[1:]; edge[:, :-1] += face[:, :-1] != face[:, 1:]
    e = (np.clip(edge, 0, 1) * img[..., 3])[..., None] * .22
    img[..., :3] = img[..., :3] * (1 - e) + e * np.array([.85, 1., .9])
    img[..., :3] *= img[..., 3:]
    img = img.reshape(size, ss, size, ss, 4).mean((1, 3))
    a = img[..., 3:]
    rgb = np.where(a > 0, img[..., :3] / np.maximum(a, 1e-6), 0)
    return Image.fromarray((np.concatenate([rgb, a], -1) * 255 + .5).clip(0, 255).astype('uint8'), 'RGBA')


def frame(i):
    b = io.BytesIO()
    trace(2 * np.pi * i / FRAMES, SIZE, SS).save(b, 'WEBP', quality=86, method=6, exact=False)
    return b.getvalue()


if __name__ == '__main__':
    if len(sys.argv) > 1:
        with Pool(4) as p:
            ims = p.starmap(trace, [(a, 420, 2) for a in (0., 1.1, 2.4, 4.4)])
        sheet = Image.new('RGBA', (1680, 420), (30, 34, 40, 255))
        for i, m in enumerate(ims):
            sheet.alpha_composite(m, (i * 420, 0))
        sheet.save(sys.argv[1]); sys.exit()
    with Pool(8) as p:
        data = p.map(frame, range(FRAMES))
    with open('assets/shard.bin', 'wb') as f:
        f.write(struct.pack('<I', FRAMES))
        for d in data:
            f.write(struct.pack('<I', len(d)))
        for d in data:
            f.write(d)
    icon = trace(1.1, 320, 3)
    icon = icon.crop(icon.getbbox())
    side = max(icon.size); sq = Image.new('RGBA', (side, side)); sq.paste(icon, ((side - icon.width) // 2, (side - icon.height) // 2))
    sq.save('assets/gem.ico', sizes=[(s, s) for s in (16, 20, 24, 32, 40, 48, 64, 128, 256)])
    print(sum(map(len, data)))

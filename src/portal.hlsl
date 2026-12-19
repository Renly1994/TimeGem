// 回看传送门：橙色火花圈撑开画面，绿色时间法阵倒转时间。所有输出为预乘透明度。
cbuffer Scene : register(b0) {
    float2 size;        // 窗口像素
    float scale;        // DPI 缩放
    float time;         // 秒，只用于火花与微弱流动
    float4 video;       // 画面矩形 x y w h
    float radius;       // 圆形传送门半径（像素）
    float morph;        // 0 圆形，1 圆角矩形
    float fire;         // 火花强度
    float spell;        // 法阵强度
    float3 spin;        // 三层法阵的转角
    float speed;        // 倒流速度，决定拖影与画面扭曲
    float blend;        // 前后两个时刻的混合
    float bloom;        // 法阵尺寸（1 为正常，扩散消失时大于 1）
    float shade;        // 画面整体亮度
    float rest;         // 倒流样张与原画的混合，1 为原画
};
Texture2D sharp : register(t0);
Texture2D past : register(t1);
Texture2D next : register(t2);
Texture2D ringMap : register(t3);
Texture2D starMap : register(t4);
Texture2D runeMap : register(t5);
SamplerState smp : register(s0);

static const float TAU = 6.2831853;

float hash(float n) { return frac(sin(n * 12.9898) * 43758.5453); }
float noise(float x) { float i = floor(x), f = frac(x); f = f * f * (3 - 2 * f); return lerp(hash(i), hash(i + 1), f); }
float noise2(float2 p) {
    float2 i = floor(p), f = frac(p); f = f * f * (3 - 2 * f);
    float n = i.x + i.y * 57;
    return lerp(lerp(hash(n), hash(n + 1), f.x), lerp(hash(n + 57), hash(n + 58), f.x), f.y);
}

float2 centre() { return video.xy + video.zw * .5; }
// 传送门形状：圆与圆角矩形之间的有向距离。
float portal(float2 p) {
    float corner = 10 * scale;
    float2 q = abs(p) - video.zw * .5 + corner;
    float box = length(max(q, 0)) + min(max(q.x, q.y), 0) - corner;
    return lerp(length(p) - radius, box, morph);
}

struct Full { float4 pos : SV_Position; };
Full vs_full(uint id : SV_VertexID) {
    Full o;
    o.pos = float4((id & 1) ? 3 : -1, (id & 2) ? -3 : 1, 0, 1);
    return o;
}

float layer(Texture2D map, float2 p, float angle, float smear) {
    float sum = 0;
    // 沿旋转方向多次采样，得到原片里那种光线拖影。
    [unroll] for (int i = 0; i < 5; i++) {
        float a = angle + smear * i;
        float s, c; sincos(a, s, c);
        float2 q = float2(p.x * c - p.y * s, p.x * s + p.y * c);
        float w = 1 - i * .18;
        sum += map.SampleLevel(smp, q * .5 + .5, 0).r * w * (all(abs(q) < 1) ? 1 : 0);
    }
    return sum / 3.2 * .45 + map.SampleLevel(smp, mul(float2x2(cos(angle), -sin(angle), sin(angle), cos(angle)), p) * .5 + .5, 0).r * .80 * (length(p) < 1 ? 1 : 0);
}

// 略微倾斜、缓慢摆动的圆盘，各层有前后视差。
float sigil(float2 p) {
    float r = min(video.z, video.w) * .43 * bloom;
    float2 sway = float2(sin(time * .9), cos(time * .7)) * .10;
    p /= r;
    p *= 1 + dot(p, sway) * .55;
    float smear = -clamp(speed, -1.5, 1.5) * .035;
    float flick = .86 + .14 * noise(time * 11);
    float v = layer(ringMap, p, spin.x, smear);
    v += layer(starMap, (p + sway * .05) , spin.y, smear * .8);
    v += layer(runeMap, (p + sway * .10), spin.z, smear * .5);
    // 后方还有一层更大、更淡的回声
    v += layer(ringMap, (p - sway * .22) / 1.16, -spin.x * .6, -smear * 1.4) * .28;
    // 能量在圆周上流动，明暗不均
    float a = atan2(p.y, p.x);
    v *= .72 + .5 * noise2(float2(a * 2.2 + time * .8, length(p) * 5 - time * 1.3));
    return v * flick;
}

float3 energy(float v) {
    // 暗部深绿，亮芯过曝为暖白。
    return v * float3(.07, .92, .24) + pow(saturate(v - .42), 1.3) * float3(1.7, .9, .9);
}

float4 ps_portal(Full i) : SV_Target {
    float2 p = i.pos.xy - centre();
    float rough = (noise(atan2(p.y, p.x) * 9 + time * 7) - .5) * 7 * scale * (1 - morph) * saturate(fire);
    float d = portal(p) + rough;
    float inside = saturate(.5 - d);
    float4 o = 0;

    // 外侧阴影，让画面从桌面上浮起来
    float ds = portal(p - float2(0, 10 * scale));
    o.a = .50 * exp(-max(ds, 0) / (15 * scale)) * saturate(1 - max(ds, 0) / (62 * scale)) * saturate(radius / (80 * scale));

    if (inside > 0) {
        float2 uv = (i.pos.xy - video.xy) / video.zw;
        float rad = length(p) / (min(video.z, video.w) * .43);
        float s = 0;
        float2 off = 0;
        if (spell > .003) {
            s = sigil(p) * spell;
            // 法阵附近的画面随时间流动而扭转
            float twist = speed * spell * .016 * exp(-pow(rad - .85, 2) * 5);
            off = float2(-p.y, p.x) * twist / video.zw;
            off += (p / max(length(p), 1)) * s * 3.5 * scale / video.zw;
        }
        float3 now = sharp.Sample(smp, uv + off).rgb;
        if (rest < 1) {
            float3 a = past.Sample(smp, uv + off).rgb, b = next.Sample(smp, uv + off * 1.6).rgb;
            now = lerp(lerp(a, b, blend), now, rest);
        }
        if (spell > .003) {
            float lum = dot(now, float3(.25, .6, .15));
            // 环境压暗并染上绿光，像被宝石照亮
            float dim = lerp(1, .60 + .22 * exp(-rad * rad * .7), spell);
            now = lerp(now, lerp(now, lum * float3(.55, 1.12, .66), .42), spell) * dim;
            now += float3(.004, .065, .018) * spell * exp(-rad * rad * .9) * (.6 + lum);
            float3 e = energy(s);
            now = 1 - (1 - saturate(now)) * exp(-e * 1.15);
        }
        // 传送门刚打开时，边缘映着火光
        now += float3(1., .42, .09) * exp(d / (26 * scale)) * .5 * saturate(fire) * (1 - morph * .6);
        o.rgb = lerp(0, saturate(now) * shade, inside);
        o.a = max(o.a * (1 - inside), inside);
    }

    // 门缘：一圈燃烧的细线，静止后只留暗红余烬
    float heat = noise2(float2(atan2(p.y, p.x) * 6 + time * 1.5, time * 2.2));
    float line_ = exp(-abs(d) / (1.5 * scale)) * (.55 + heat) + exp(-abs(d) / (9 * scale)) * .30 * heat;
    float3 rim = line_ * fire * (float3(1., .40, .08) + float3(.0, .35, .30) * saturate(line_ - .6));
    o.rgb = saturate(o.rgb + rim);
    o.a = saturate(max(o.a, max(rim.r, max(rim.g, rim.b)) * .9));
    // 静止时的发丝描边
    float hair = exp(-pow((d - .5) / (.8 * scale), 2)) * .20 * morph * (1 - saturate(fire));
    o.rgb += hair * float3(.75, 1, .85);
    o.a = saturate(o.a + hair);
    return o;
}

// 火花：无状态粒子。每颗沿切线甩出，受重力下坠，由白炽冷却到暗红。
struct Spark { float4 pos : SV_Position; float2 uv : TEXCOORD0; float3 color : COLOR0; };
Spark vs_spark(uint v : SV_VertexID, uint n : SV_InstanceID) {
    float id = n;
    float life = .35 + hash(id + .1) * .75;
    float cycle = time / life + hash(id + .2);
    float lap = floor(cycle), age = frac(cycle);
    float seed = id + lap * 17.31;
    float angle = hash(seed + .3) * TAU + (time - age * life) * 5.5;
    float2 dir; sincos(angle, dir.y, dir.x);
    // 沿射线求门缘位置
    float lo = 0, hi = length(video.zw);
    [unroll] for (int k = 0; k < 11; k++) { float m = (lo + hi) * .5; if (portal(dir * m) > 0) hi = m; else lo = m; }
    float2 base = dir * lo;
    float2 tangent = float2(-dir.y, dir.x);
    float kick = pow(hash(seed + .4), 2.2);
    float reach = (60 + 250 * kick) * scale * lerp(1, .35, morph);
    float2 vel = (tangent * (1 + .4 * hash(seed + .5)) + dir * (hash(seed + .6) * .9 - .12)) * reach;
    float t = age * life;
    float drag = (1 - exp(-t * 2.6)) / 2.6;
    float2 gravity = float2(0, 190 * scale);
    float2 at = base + vel * drag + gravity * t * t * .5;
    float2 now = vel * exp(-t * 2.6) + gravity * t;
    float2 along = normalize(now + 1e-3), side = float2(-along.y, along.x);
    float len = clamp(length(now) * .035, 1.5 * scale, 22 * scale), wide = lerp(1.25, .65, age) * scale * (.8 + hash(id) * .7);
    float2 c = float2((v & 1) ? 1 : -1, (v & 2) ? 1 : -1);
    float2 px = centre() + at + along * c.x * (len + wide) + side * c.y * wide * 2;
    Spark o;
    o.pos = float4(px / size * float2(2, -2) + float2(-1, 1), 0, 1);
    o.uv = c;
    float heat = 1 - age;
    float3 col = lerp(float3(.75, .12, .02), float3(1., .52, .13), saturate(heat * 1.6)) + float3(.3, .55, .5) * pow(heat, 5);
    // fire 同时控制粒子数量与亮度
    float on = hash(id + .9) < fire ? 1 : 0;
    o.color = col * on * heat * (.7 + .6 * hash(seed)) * saturate(fire * 3) * 1.3;
    if (on == 0) o.pos = float4(-9, -9, 0, 1);
    return o;
}
float4 ps_spark(Spark i) : SV_Target {
    float f = exp(-i.uv.y * i.uv.y * 3.5) * saturate(1 - i.uv.x * i.uv.x) * saturate(.35 + i.uv.x * .65 + .3);
    float3 c = i.color * f;
    return float4(c, max(c.r, max(c.g, c.b)) * .8);
}

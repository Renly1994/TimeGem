// 宝石与时间盘：所有图形都是带距离函数的矩形，一次绘制完成。输出为预乘透明度。
struct Item {
    float4 axes;     // 局部 x、y 轴在屏幕上的方向与长度
    float2 at;       // 中心像素
    float2 size;     // 半宽、半高（局部单位）
    float4 uv;       // 文字的贴图范围，或法阵三层的转角
    float4 color;
    float kind;      // 0 圆角矩形，1 柔光，2 文字，3 宝石，4 法阵
    float radius;
    float width;     // 描边宽度，0 为填充；宝石为是否点亮
    float slice;
};
StructuredBuffer<Item> items : register(t0);
Texture2DArray gems : register(t1);
Texture2D words : register(t2);
Texture2DArray lights : register(t3);
SamplerState smp : register(s0);
cbuffer View : register(b0) { float2 view; float fade; float unused; };

struct V { float4 pos : SV_Position; float2 p : TEXCOORD0; nointerpolation uint id : TEXCOORD1; };
V vs_skin(uint v : SV_VertexID, uint n : SV_InstanceID) {
    Item i = items[n];
    float unit = max(length(i.axes.xy), 1e-4);
    float2 c = float2((v & 1) ? 1 : -1, (v & 2) ? 1 : -1);
    float pad = i.kind == 0 ? i.width * .5 + 1 / unit : 0;
    float2 p = c * (i.size + pad);
    float2 px = i.at + i.axes.xy * p.x + i.axes.zw * p.y;
    V o;
    o.pos = float4(px / view * float2(2, -2) + float2(-1, 1), 0, 1);
    o.p = p;
    o.id = n;
    return o;
}
float layer(float2 q, float a, float slice) {
    float s, c;
    sincos(a, s, c);
    float2 u = float2(q.x * c - q.y * s, q.x * s + q.y * c);
    return all(abs(u) < 1) ? lights.SampleLevel(smp, float3(u * .5 + .5, slice), 0).r : 0;
}
// 第二个输出是逐通道的遮盖量，法阵的光据此以“滤色”方式叠加。
struct Out { float4 color : SV_Target0; float4 cover : SV_Target1; };
Out ps_skin(V v) {
    Item i = items[v.id];
    float unit = length(i.axes.xy);
    float4 o = 0;
    Out r;
    if (i.kind == 4) {
        float2 q = v.p / i.size;
        float e = dot(q, q) < 1 ? (layer(q, i.uv.x, 0) + layer(q, i.uv.y, 1) + layer(q, i.uv.z, 2)) * i.color.a : 0;
        float hot = max(e - .42, 0);
        float3 c = min(float3(e * .09 + hot * 1.3, e * .95 + hot * .7, e * .26 + hot * .9), 1) * fade;
        r.color = r.cover = float4(c, max(c.r, max(c.g, c.b)));
        return r;
    }
    if (i.kind == 3) {
        o = gems.Sample(smp, float3(v.p / i.size * .5 + .5, i.slice));
        if (i.width < .5) o.rgb = dot(o.rgb, float3(.25, .625, .125)) * float3(.5, .66, .6);
    } else {
        float a;
        if (i.kind == 2) {
            a = words.SampleLevel(smp, lerp(i.uv.xy, i.uv.zw, v.p / i.size * .5 + .5), 0).r;
        } else if (i.kind == 1) {
            a = saturate(1 - length(v.p / i.size));
        } else {
            float2 q = abs(v.p) - i.size + i.radius;
            float d = length(max(q, 0)) + min(max(q.x, q.y), 0) - i.radius;
            if (i.width > 0) d = abs(d) - i.width * .5;
            a = saturate(.5 - d * unit);
        }
        o = float4(i.color.rgb, 1) * i.color.a * a;
    }
    r.color = o * fade;
    r.cover = r.color.aaaa;
    return r;
}

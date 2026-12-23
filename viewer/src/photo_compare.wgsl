// 写真と地形はどちらも sRGB テクスチャ。比較は表示に近い明るさで行う。
@group(0) @binding(0) var photo: texture_2d<f32>;
@group(0) @binding(1) var photo_sampler: sampler;
@group(1) @binding(0) var terrain: texture_2d<f32>;
@group(1) @binding(1) var terrain_sampler: sampler;

struct Vertex {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) @interpolate(flat) mode: u32,
    @location(2) @interpolate(flat) crop: vec4<f32>,
}

@vertex fn vs(@builtin(vertex_index) i:u32, @location(0) crop:vec4<f32>, @location(1) mode:u32) -> Vertex {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return Vertex(vec4<f32>(uv * vec2<f32>(2.,-2.) + vec2<f32>(-1.,1.),0.,1.),uv,mode,crop);
}

fn colors(uv:vec2<f32>, crop:vec4<f32>) -> vec2<f32> {
    let weights = vec3<f32>(0.2126,0.7152,0.0722);
    // 地形は表示範囲だけ描画される。写真も同じ範囲を参照する。
    let photo_uv = crop.xy + clamp(uv,vec2<f32>(0.),vec2<f32>(1.)) * crop.zw;
    let a = dot(textureSampleLevel(photo,photo_sampler,photo_uv,0.).rgb,weights);
    let b = dot(textureSampleLevel(terrain,terrain_sampler,uv,0.).rgb,weights);
    return sqrt(vec2<f32>(a,b));
}

@fragment fn fs(v:Vertex) -> @location(0) vec4<f32> {
    let c = colors(v.uv,v.crop);
    let dx = dpdx(v.uv) * 1.5;
    let dy = dpdy(v.uv) * 1.5;
    var rgb:vec3<f32>;
    if ((v.mode & 1u) == 0u) {
        // 明暗差が小さい箇所も見えるように増幅する。
        rgb = vec3<f32>(min(1.,abs(c.x-c.y)*2.));
    } else {
        // 光源の向きで明暗が反転しても同じ稜線になるよう、勾配の大きさを使う。
        let gx = colors(v.uv+dx,v.crop)-colors(v.uv-dx,v.crop);
        let gy = colors(v.uv+dy,v.crop)-colors(v.uv-dy,v.crop);
        let edge = smoothstep(vec2<f32>(0.015),vec2<f32>(0.23),sqrt(gx*gx+gy*gy));
        let base = 0.24*c.x;
        rgb = vec3<f32>(base)+(1.-base)*vec3<f32>(edge.x,edge.y,edge.y);
    }
    if ((v.mode & 2u) != 0u) {
        rgb = select(rgb/12.92,pow((rgb+0.055)/1.055,vec3<f32>(2.4)),rgb>vec3<f32>(0.04045));
    }
    return vec4<f32>(rgb,1.);
}

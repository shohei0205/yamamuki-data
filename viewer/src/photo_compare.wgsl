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
    @location(3) @interpolate(flat) opacity: f32,
}

@vertex fn vs(@builtin(vertex_index) i:u32, @location(0) crop:vec4<f32>, @location(1) mode:u32, @location(2) opacity:f32) -> Vertex {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return Vertex(vec4<f32>(uv * vec2<f32>(2.,-2.) + vec2<f32>(-1.,1.),0.,1.),uv,mode,crop,opacity);
}

fn brightness(color:vec3<f32>) -> f32 {
    return sqrt(dot(color,vec3<f32>(0.2126,0.7152,0.0722)));
}

fn terrain_brightness(uv:vec2<f32>) -> f32 {
    return brightness(textureSampleLevel(terrain,terrain_sampler,uv,0.).rgb);
}

fn gamma(color:vec3<f32>) -> vec3<f32> {
    return select(color*12.92,1.055*pow(color,vec3<f32>(1./2.4))-0.055,color>vec3<f32>(0.0031308));
}

@fragment fn fs(v:Vertex) -> @location(0) vec4<f32> {
    // 地形は表示範囲だけ描画される。写真も同じ範囲を参照する。
    let photo_uv = v.crop.xy + v.uv*v.crop.zw;
    let original = textureSampleLevel(photo,photo_sampler,photo_uv,0.).rgb;
    let dx = dpdx(v.uv) * 1.5;
    let dy = dpdy(v.uv) * 1.5;
    var rgb:vec3<f32>;
    if ((v.mode & 1u) == 0u) {
        // 明暗差が小さい箇所も見えるように増幅する。
        let ground = textureSampleLevel(terrain,terrain_sampler,v.uv,0.).rgb;
        let difference = min(1.,abs(brightness(original)-brightness(ground))*2.);
        let balance = 2. * v.opacity - 1.;
        rgb = mix(vec3<f32>(difference),gamma(select(ground,original,balance>0.)),abs(balance));
    } else {
        // 地形の輪郭だけを水色で重ね、線のない部分は写真の色を保つ。
        let gx = terrain_brightness(v.uv+dx)-terrain_brightness(v.uv-dx);
        let gy = terrain_brightness(v.uv+dy)-terrain_brightness(v.uv-dy);
        let edge = smoothstep(0.015,0.23,length(vec2<f32>(gx,gy)));
        let strength = edge * (1. - v.opacity*v.opacity);
        rgb = mix(gamma(original),vec3<f32>(0.,1.,1.),strength);
    }
    if ((v.mode & 2u) != 0u) {
        rgb = select(rgb/12.92,pow((rgb+0.055)/1.055,vec3<f32>(2.4)),rgb>vec3<f32>(0.04045));
    }
    return vec4<f32>(rgb,1.);
}

struct ElevationStyle {
    step: f32,
    offset: f32,
    bands: f32,
    line_interval: f32,
    shade_meters_per_pixel: f32,
    shade_strength: f32,
    shade_blur_meters: f32,
}

fn spline(t: f32) -> vec4<f32> {
    let r = 1.0 - t;
    return vec4<f32>(
        r * r * r, 4.0 - 6.0 * t * t + 3.0 * t * t * t,
        4.0 - 6.0 * r * r + 3.0 * r * r * r, t * t * t,
    ) / 6.0;
}

fn spline_gradient(t: f32) -> vec4<f32> {
    let r = 1.0 - t;
    return vec4<f32>(-0.5 * r * r, -2.0 * t + 1.5 * t * t, 2.0 * r - 1.5 * r * r, 0.5 * t * t);
}

struct Profile {
    code: f32,
    gradient: vec2<f32>,
    complete: bool,
}

fn cardinal(t: f32) -> vec4<f32> {
    let t2 = t * t;
    let t3 = t2 * t;
    return 0.5 * vec4<f32>(-t + 2.0 * t2 - t3, 2.0 - 5.0 * t2 + 3.0 * t3,
        t + 4.0 * t2 - 3.0 * t3, -t2 + t3);
}

fn cardinal_gradient(t: f32) -> vec4<f32> {
    let t2 = t * t;
    return 0.5 * vec4<f32>(-1.0 + 4.0 * t - 3.0 * t2, -10.0 * t + 9.0 * t2,
        1.0 + 8.0 * t - 9.0 * t2, -2.0 * t + 3.0 * t2);
}

fn profile(raster: texture_2d<f32>, cell: vec2<i32>, fraction: vec2<f32>, preserve_samples: bool) -> Profile {
    let wx = select(spline(fraction.x), cardinal(fraction.x), preserve_samples);
    let wy = select(spline(fraction.y), cardinal(fraction.y), preserve_samples);
    let gx = select(spline_gradient(fraction.x), cardinal_gradient(fraction.x), preserve_samples);
    let gy = select(spline_gradient(fraction.y), cardinal_gradient(fraction.y), preserve_samples);
    var weight = vec3<f32>(0.0);
    var sum = vec3<f32>(0.0);
    var complete = true;
    var low = 255.0;
    var high = 0.0;
    for (var row = 0; row < 4; row += 1) {
        for (var col = 0; col < 4; col += 1) {
            let code = u32(round(textureLoad(raster, cell + vec2<i32>(col - 1, row - 1), 0).r * 255.0));
            if code != 255u {
                let w = vec3<f32>(wx[col] * wy[row], gx[col] * wy[row], wx[col] * gy[row]);
                weight += w;
                sum += f32(code) * w;
                if row > 0 && row < 3 && col > 0 && col < 3 {
                    low = min(low, f32(code));
                    high = max(high, f32(code));
                }
            } else {
                complete = false;
            }
        }
    }
    if weight.x < 0.0001 {
        return Profile(0.0, vec2<f32>(0.0), false);
    }
    let code = sum.x / weight.x;
    // 元の画素を通る補間とし、周囲に存在しない極値を作らない。
    if preserve_samples && complete && (code < low || code > high) {
        return Profile(clamp(code, low, high), vec2<f32>(0.0), true);
    }
    return Profile(code, (sum.yz - code * weight.yz) / weight.x, complete);
}

fn relief_color(height: f32) -> vec3<f32> {
    if height < 0.0 {
        return select(vec3<f32>(45.0, 140.0, 180.0), vec3<f32>(45.0, 99.0, 180.0), height < -1.0) / 255.0;
    }
    var previous = gsi_relief[0];
    for (var index = 1u; index < 14u; index += 1u) {
        let next = gsi_relief[index];
        if height <= next.x {
            return mix(previous.yzw, next.yzw, (height - previous.x) / (next.x - previous.x)) / 255.0;
        }
        previous = next;
    }
    return previous.yzw / 255.0;
}

fn contour_ink(style: ElevationStyle, sample: Profile, dx: vec2<f32>, dy: vec2<f32>) -> f32 {
    let code = sample.code;
    let height = code * style.step + style.offset;
    let interval = style.line_interval;
    let level = round(height / interval) * interval;
    // 区画内で傾きが連続な曲面から、画面上の線幅を求める。
    let gradient = sample.gradient;
    let change = length(vec2<f32>(dot(gradient, dx), dot(gradient, dy)));
    if level < interval || change <= 0.000001 {
        return 0.0;
    }
    // 丸めでできた平坦部の端に線が張り付くのを避ける。
    let bias = min(0.25 * style.step, 6.25);
    let from_level = code - (level - style.offset - bias) / style.step;
    let radius = select(0.4, 0.8, level % 500.0 == 0.0);
    let density = change * style.step / interval;
    let fade = 1.0 - smoothstep(0.8, 1.4, density);
    return fade * clamp(radius + 0.5 - abs(from_level) / change, 0.0, 1.0);
}

fn hillshade_gain(sample: Profile, style: ElevationStyle) -> f32 {
    let slope = sample.gradient * style.step / style.shade_meters_per_pixel;
    let normal = normalize(vec3<f32>(-slope, 1.0));
    let light = normalize(vec3<f32>(-1.0, -1.0, 1.4));
    return clamp(1.0 + style.shade_strength * (dot(normal, light) - light.z), 0.25, 1.3);
}

fn shade_weight(distance: f32, inverse_radius: f32) -> vec2<f32> {
    let t = distance * inverse_radius;
    let window = max(0.0, 1.0 - t * t);
    return window * window * vec2<f32>(window, -6.0 * inverse_radius * t);
}

fn shade_profile(raster: texture_2d<f32>, cell: vec2<i32>, fraction: vec2<f32>,
    footprint: f32, style: ElevationStyle) -> Profile {
    // 拡大時は、量子化で平らになった斜面を広めに見て傾斜を求める。
    // 固定 LOD でも、元の標高画素が画面で識別できる倍率では平滑化を弱めない。
    // LOD が変わっても、傾斜を求める地上半径を設定した距離にそろえる。
    let radius = clamp(style.shade_blur_meters / style.shade_meters_per_pixel, 2.0, 14.0);
    let smoothing = (1.0 - smoothstep(1.0, 2.0, footprint)) * smoothstep(2.0, 3.0, radius);
    if smoothing <= 0.0 {
        return profile(raster, cell, fraction, false);
    }
    var weight = vec3<f32>(0.0);
    var sum = vec3<f32>(0.0);
    let inverse_radius = 1.0 / radius;
    let extent = i32(ceil(radius));
    for (var row = 1 - extent; row <= extent; row += 1) {
        let y = shade_weight(fraction.y - f32(row), inverse_radius);
        for (var col = 1 - extent; col <= extent; col += 1) {
            let code = round(textureLoad(raster, cell + vec2<i32>(col, row), 0).r * 255.0);
            if code < 255.0 {
                let x = shade_weight(fraction.x - f32(col), inverse_radius);
                let w = vec3<f32>(x.x * y.x, x.y * y.x, x.x * y.y);
                weight += w;
                sum += code * w;
            }
        }
    }
    if weight.x < 0.0001 {
        return Profile(0.0, vec2<f32>(0.0), false);
    }
    let code = sum.x / weight.x;
    let gradient = (sum.yz - code * weight.yz) / weight.x;
    if smoothing >= 1.0 {
        return Profile(code, gradient, false);
    }
    let ordinary = profile(raster, cell, fraction, false);
    return Profile(code, mix(ordinary.gradient, gradient, smoothing), false);
}

fn elevation_position(raster: texture_2d<f32>, uv: vec2<f32>) -> vec2<f32> {
    // GPU では隣接タイルから補った 14 画素の余白を両端に持つ。
    return uv * f32(textureDimensions(raster).x - 28u) + 13.5;
}

fn elevation_gain(raster: texture_2d<f32>, uv: vec2<f32>, style: ElevationStyle) -> f32 {
    let position = elevation_position(raster, uv);
    let footprint = max(length(dpdx(position)), length(dpdy(position)));
    let cell = vec2<i32>(floor(position));
    let sample = shade_profile(raster, cell, fract(position), footprint, style);
    return hillshade_gain(sample, style);
}

fn elevation_pixel(raster: texture_2d<f32>, uv: vec2<f32>, style: ElevationStyle) -> vec4<f32> {
    let position = elevation_position(raster, uv);
    let cell = vec2<i32>(floor(position));
    let fraction = fract(position);
    let values = vec4<u32>(
        u32(round(textureLoad(raster, cell, 0).r * 255.0)),
        u32(round(textureLoad(raster, cell + vec2<i32>(1, 0), 0).r * 255.0)),
        u32(round(textureLoad(raster, cell + vec2<i32>(0, 1), 0).r * 255.0)),
        u32(round(textureLoad(raster, cell + vec2<i32>(1, 1), 0).r * 255.0)),
    );
    // 欠損の画素を除き、残った重みで標高を補間する。
    let weights = select(vec4<f32>(0.0), vec4<f32>(
        (1.0 - fraction.x) * (1.0 - fraction.y),
        fraction.x * (1.0 - fraction.y),
        (1.0 - fraction.x) * fraction.y,
        fraction.x * fraction.y,
    ), values != vec4<u32>(255u));
    let weight = dot(weights, vec4<f32>(1.0));
    let codes = vec4<f32>(values);
    let dx = dpdx(position);
    let dy = dpdy(position);
    var ink = 0.0;
    var shade = 1.0;
    if style.line_interval > 0.0 {
        var sample = profile(raster, cell, fraction, true);
        if !sample.complete {
            sample = profile(raster, cell, fraction, false);
        }
        ink = contour_ink(style, sample, dx, dy);
    }
    if style.shade_meters_per_pixel > 0.0 {
        let sample = shade_profile(raster, cell, fraction, max(length(dx), length(dy)), style);
        shade = hillshade_gain(sample, style);
    }
    var color = vec3<f32>(0.74);
    if style.bands > 0.0 {
        let height = dot(codes * style.step + vec4<f32>(style.offset), weights) / max(weight, 0.0001);
        color = relief_color(height);
    }
    let dark = vec3<f32>(49.0, 69.0, 44.0) / 255.0;
    let base_alpha = max(style.bands, select(0.0, 0.62, style.shade_meters_per_pixel > 0.0));
    let alpha = ink + base_alpha * (1.0 - ink);
    let shaded = clamp(color * shade, vec3<f32>(0.0), vec3<f32>(1.0));
    color = (dark * ink + shaded * (base_alpha * (1.0 - ink))) / max(alpha, 0.0001);
    return vec4<f32>(color, select(0.0, alpha, weight > 0.0));
}

struct Vertex {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

struct Settings {
    step: f32,
    offset: f32,
    bands: f32,
    line_interval: f32,
    shade_meters_per_pixel: f32,
    shade_strength: f32,
    shade_blur_meters: f32,
    srgb: f32,
}

@group(0) @binding(0) var raster: texture_2d<f32>;
@group(1) @binding(0) var<uniform> settings: Settings;

@vertex
fn vertex(@location(0) position: vec2<f32>, @location(1) uv: vec2<f32>) -> Vertex {
    return Vertex(vec4<f32>(position, 0.0, 1.0), uv);
}

@fragment
fn fragment(input: Vertex) -> @location(0) vec4<f32> {
    let style = ElevationStyle(settings.step, settings.offset, settings.bands,
        settings.line_interval, settings.shade_meters_per_pixel, settings.shade_strength, settings.shade_blur_meters);
    var pixel = elevation_pixel(raster, input.uv, style);
    if settings.srgb > 0.0 {
        pixel = vec4<f32>(select(pow((pixel.rgb + 0.055) / 1.055, vec3<f32>(2.4)),
            pixel.rgb / 12.92, pixel.rgb <= vec3<f32>(0.04045)), pixel.a);
    }
    return pixel;
}

@fragment
fn shade(input: Vertex) -> @location(0) vec4<f32> {
    let style = ElevationStyle(settings.step, settings.offset, 0.0, 0.0,
        settings.shade_meters_per_pixel, settings.shade_strength, settings.shade_blur_meters);
    let gain = elevation_gain(raster, input.uv, style);
    let factor = select(gain, pow(gain, 2.2), settings.srgb > 0.0);
    return vec4<f32>(vec3<f32>(factor * 0.5), 0.0);
}

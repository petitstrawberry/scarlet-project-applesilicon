struct Vertex { @builtin(position) position: vec4<f32>, @location(0) color: vec4<f32> }
@vertex fn vs_main(@builtin(vertex_index) index: u32) -> Vertex {
    var positions = array<vec2<f32>,3>(vec2(-0.75,-0.65),vec2(0.65,-0.55),vec2(0.05,0.70));
    var result: Vertex;
    result.position = vec4(positions[index % 3u], 0.5, 1.0);
    result.color = vec4(f32(index & 1u), f32((index >> 1u) & 1u), 0.25, 1.0);
    return result;
}
@fragment fn fs_main(@location(0) color: vec4<f32>) -> @location(0) vec4<f32> {
    return vec4(color.rgb * vec3(0.8,0.6,0.9),color.a);
}

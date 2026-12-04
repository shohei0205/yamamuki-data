// 旧画面で実際に描いた格子の頂点をGPUで一度だけ再現する。
// 描画側の各頂点・各画素で隣接4頂点の接合計算を繰り返さない。
@group(2) @binding(0) var<storage,read_write> previousOutput:array<vec4<f32>>;
@group(2) @binding(1) var<storage,read> previousJobs:array<vec4<u32>>;
@compute @workgroup_size(64) fn prepare_previous_mesh(@builtin(global_invocation_id) id:vec3<u32>) {
 if id.y>=arrayLength(&previousJobs){return;}
 let job=previousJobs[id.y];
 if id.x>=job.w{return;}
 let value=previousVertex(id.x,previousPatch(job.y),job.x);
 previousOutput[job.z+id.x]=vec4(value,0.);
}

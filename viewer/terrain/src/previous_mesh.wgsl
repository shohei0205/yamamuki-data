// 旧画面で実際に描いた格子の頂点をGPUで一度だけ再現する。
// 描画側の各頂点・各画素で隣接4頂点の接合計算を繰り返さない。
@group(2) @binding(0) var<storage,read_write> previousOutput:array<vec4<f32>>;
@group(2) @binding(1) var<storage,read> previousJobs:array<vec4<u32>>;
@group(2) @binding(2) var<storage,read_write> cameraGround:f32;
@compute @workgroup_size(64) fn prepare_previous_mesh(@builtin(global_invocation_id) id:vec3<u32>) {
 if id.y>=arrayLength(&previousJobs){return;}
 let job=previousJobs[id.y];
 if id.x>=job.w{return;}
 let value=previousVertex(id.x,previousPatch(job.y),job.x);
 previousOutput[job.z+id.x]=vec4(value,0.);
}

// 画面に出る三角形に頼らず、カメラ直下を覆う最も細かい地形から標高を求める。
@compute @workgroup_size(1) fn prepare_camera_ground(){
 let q=view.surfaceEye.xy;
 var owner=0xffffffffu;
 var step=1e30;
 for(var id=0u;id<view.extra.x;id++){
  let r=records[id];
  let spacing=r.bounds.z/f32(r.data.y);
  if inside(q,r)&&spacing<step{owner=id;step=spacing;}
 }
 cameraGround=0.;
 if owner!=0xffffffffu{
  cameraGround=select(0.,1.,view.surfaceEye.z<blend(q,owner,false).x);
 }
}

// 旧画面で実際に描いた格子の頂点をGPUで一度だけ再現する。
// 描画側の各頂点・各画素で隣接4頂点の接合計算を繰り返さない。
@group(2) @binding(0) var<storage,read_write> previousVertices:array<vec4<f32>>;
@group(2) @binding(1) var<storage,read> previousJobs:array<vec4<u32>>;
@group(2) @binding(2) var<storage,read_write> cameraGround:vec4<f32>;
@compute @workgroup_size(64) fn prepare_previous_mesh(@builtin(global_invocation_id) id:vec3<u32>) {
 if id.y>=arrayLength(&previousJobs){return;}
 let job=previousJobs[id.y];
 if id.x>=job.w{return;}
 let value=previousVertex(id.x,previousPatch(job.y),job.x);
 previousVertices[job.z+id.x]=vec4(value,0.);
}

// 画面に出る三角形に頼らず、その座標を覆う最も細かい地形を選ぶ。
fn groundOwner(q:vec2<f32>)->u32{
 var owner=0xffffffffu;
 var step=1e30;
 for(var id=0u;id<view.extra.x;id++){
  let r=records[id];
  let spacing=r.bounds.z/f32(r.data.y);
  let best=records[select(id,owner,owner!=0xffffffffu)];
  let preferred=r.bounds.w<best.bounds.w||(r.bounds.w==best.bounds.w
   &&(r.data.z>best.data.z||(r.data.z==best.data.z&&spacing<step)));
  if inside(q,r)&&preferred{owner=id;step=spacing;}
 }
 return owner;
}

@compute @workgroup_size(1) fn prepare_camera_ground(){
 let q=view.surfaceEye.xy;
 cameraGround=vec4(0.);
 if (view.extra.w&256u)==0u{
  let owner=groundOwner(q);
  if owner!=0xffffffffu{
   cameraGround.x=select(0.,1.,view.surfaceEye.z<blend(q,owner,false).x);
  }
  return;
 }
 if view.surfaceEye.w<=0.{return;}
 let radius=view.surfaceEye.w/view.offset.z;
 var heights:array<f32,8>;
 var count=0u;
 // 円周の中央値を使うと、一方向の谷や岩に足元の高さが引っ張られにくい。
 for(var i=0u;i<8u;i++){
  let angle=f32(i)*0.7853981634;
  let samplePos=q+radius*vec2(cos(angle),sin(angle));
  let owner=groundOwner(samplePos);
  if owner==0xffffffffu{continue;}
  let height=surface(samplePos,owner).x;
  var index=count;
  while index>0u{
   if heights[index-1u]<=height{break;}
   heights[index]=heights[index-1u];
   index-=1u;
  }
  heights[index]=height;
  count+=1u;
 }
 if count>=4u{
  cameraGround.y=0.5*(heights[(count-1u)/2u]+heights[count/2u]);
  cameraGround.z=1.;
 }
}

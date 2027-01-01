"""大量地点のページ分割、マーカー上限、別スレッドの読み込みを確認する。"""
from pathlib import Path
import shutil
import subprocess
import unittest

class LargeViewerTests(unittest.TestCase):
    @unittest.skipUnless(shutil.which('node'), 'Node.js が必要です')
    def test_paging_marker_budget_and_file_loading(self):
        page=(Path(__file__).resolve().parents[1]/'viewer.html').read_text(encoding='utf-8')
        provenance=page.split('function provenanceOf(',1)[1].split('const LARGE_POINT_LIMIT=',1)[0]
        provenance='function provenanceOf('+provenance
        helpers=page.split('const LARGE_POINT_LIMIT=',1)[1].split('let points=[];',1)[0]
        labels='const sourceLabels='+page.split('const sourceLabels=',1)[1].split('function refreshProvenanceFilters()',1)[0]
        validation='function validateAliasReadings('+page.split('function validateAliasReadings(',1)[1].split('function parseSupplement(',1)[0]
        parser='function entriesFromJson('+page.split('function entriesFromJson(',1)[1].split('const fileInput=',1)[0]
        worker_dependencies="\n".join(next(line for line in page.splitlines() if line.startswith("function "+name+"(")) for name in ("validateRelatedIds","supplementKey"))
        parser=worker_dependencies+"\n"+validation+parser
        checks=r"""
const assert=require('node:assert/strict'),vm=require('node:vm'),zlib=require('node:zlib');
const areas=entriesFromJson(JSON.parse(require('node:fs').readFileSync('mountain-areas/mountain-areas.json','utf8')));
assert.equal(areas.length,218);
assert.equal(areas.filter(p=>p.tags.includes('ご当地アルプス')).length,33);
assert.equal(areas.filter(p=>p.tags.includes('ご当地アルプス（別名）')).length,3);
assert.equal(areas.find(p=>p.pointName==='富岡アルプス').source.parentId,'mountain-areas:kanto');
assert.equal(areas.find(p=>p.pointName==='房州アルプス').source.parentId,'mountain-areas:boso');
for(const name of ['余市三山','沼津アルプス','丹沢山地','海部山地']){
  assert.ok(areas.some(p=>p.pointName===name));
}
for(const name of ['三原山（伊豆大島）','天上山','雄山','八丈富士','三原山（八丈島）']){
  assert.equal(areas.find(p=>p.pointName===name).source.parentId,'mountain-areas:izu-islands');
}
assert.equal(areas.find(p=>p.pointName==='尾瀬').source.parentId,'mountain-areas:echigo');
assert.ok(areas.find(p=>p.pointName==='朝日連峰').source.aliases.some(a=>a.name==='朝日山地'));
assert.equal(areas.find(p=>p.pointName==='富士山').source.parentId,null);
assert.equal(areas.find(p=>p.pointName==='高尾・陣馬').source.parentId,'mountain-areas:kanto');
assert.equal(areas.find(p=>p.pointName==='白馬連峰').source.parentId,'mountain-areas:ushiro-tateyama');
const water={schemaFormat:'yamamuki-points',schemaVersion:6,points:[{id:'lake',name:'湖',type:'lake',latitude:35,longitude:139,provenance:{dataSource:'vector',elevationSource:'normal_pool'}}]};
assert.equal(entriesFromJson(water).length,1);
assert.throws(()=>entriesFromJson({...water,schemaVersion:7}));
assert.match(sourceLabels.normal_pool,/常時満水位/);
const tower={pointName:'塔',elevation:1.9,source:{type:'landmark',heightM:634,baseDiameterM:65,topDiameterM:6}};
assert.deepEqual(pointProvenanceDetails({source:{type:'landmark',provenance:{dataSource:'gsi_std',elevationSource:'dem1a_png'}}}).map(row=>row.value),['[gsi_std] 国土地理院：標準地図','[dem1a_png] DEM1A']);
assert.deepEqual(landmarkDetails(tower).map(row=>row.value),['1.9 m','634 m','635.9 m','65 m','6 m']);
assert.equal(mapPointDescription(tower),'塔 / 地盤標高: 1.9 m / 地上高: 634 m / 頂部の標高: 635.9 m');
assert.equal(mapPointDescription({...tower,elevation:null}),'塔 / 地上高: 634 m');
assert.deepEqual(landmarkDetails({source:{type:'landmark',topDiameterM:0}}),[{label:'上側の直径（近似）',value:'0 m'}]);
assert.deepEqual(landmarkDetails({source:{type:'peak'}}),[]);
assert.deepEqual(landmarkDetails({source:{type:'lake',areaM2:15800,boundingBoxWidthM:200,boundingBoxDepthM:80}}).map(d=>d.value),['15,800 m²','200 m','80 m']);
assert.deepEqual(landmarkDetails({source:{type:'lake'}}),[]);
assert.deepEqual(landmarkDetails({source:{type:'dam'}}),[]);
assert.equal(mapPointDescription({pointName:'山',elevation:100}),'山 / 標高: 100 m');
let terminated=0;
globalThis.Worker=class{
 constructor(url){this.url=url;}
 async postMessage(file){try{const code=await(await fetch(this.url)).text();const context={Response,DecompressionStream,Uint8Array,postMessage:data=>this.onmessage({data})};vm.createContext(context);vm.runInContext(code,context);await context.onmessage({data:file});}catch(error){this.onerror(error);}}
 terminate(){terminated++;}
};
(async()=>{
 const order=Array.from({length:779673},(_,i)=>i);
 const first=virtualWindow(order.length,0,440);assert.equal(first.start,0);assert.ok(first.end<50);assert.equal(first.height,8000000);
 const middle=virtualWindow(order.length,4000000,440);assert.ok(middle.start>300000&&middle.end<500000);assert.ok(middle.end-middle.start<50);
 const last=virtualWindow(order.length,8000000-440,440);assert.equal(last.end,order.length);assert.ok(last.end-last.start<50);
 const empty=virtualWindow(0,0,440);assert.equal(empty.start,0);assert.equal(empty.end,0);
 const small=virtualWindow(5,0,440);assert.equal(small.end,5);
 const limited=boundedMapIndices(order,779672);assert.equal(limited.length,10000);assert.equal(new Set(limited).size,10000);assert.ok(limited.includes(779672));
 assert.deepEqual(boundedMapIndices([1,2],null),[1,2]);
 assert.ok(Object.keys(osmClassificationLabels).length>=850);
 assert.equal(provenanceOptionText('amenity=toilets','classification',2),'[amenity=toilets] トイレ (2 件)');
 assert.equal(provenanceLabel('shop=hairdresser','classification'),'理容店・美容院');
 assert.equal(provenanceLabel('natural=saddle','classification'),'鞍部・峠');
 assert.equal(provenanceLabel('public_transport=stop_position','classification'),'公共交通の車両が停車する位置');
 assert.equal(provenanceLabel('shop=unlisted_value','classification'),'店舗（説明未登録）');
 assert.equal(provenanceValueText('shop=unlisted_value','classification'),'[shop=unlisted_value] 店舗（説明未登録）');
 assert.equal(provenanceLabel('new_key=new_value','classification'),'new_key=new_value');
 assert.equal(provenanceLabel('osm','dataSource'),'OpenStreetMap');
 const meta={dataSource:'vector',classification:'661',elevationSource:'dem5a_png'};
 const point={source:{id:'1',provenance:meta},elevation:870.12};
 assert.deepEqual(pointProvenanceDetails(point),[{label:'出典',value:'[vector] 国土地理院：ベクトルタイル'},{label:'取得元での分類',value:'[661] 神社'},{label:'標高の出典',value:'[dem5a_png] DEM5A'}]);
 assert.equal(provenanceLabel('9999','classification'),'注記コード 9999');
 assert.equal(provenanceLabel('832','classification'),'峠（拡大表示用）');
 assert.ok(provenanceLabel('323','classification').includes('半島'));
 assert.equal(provenanceLabel('3217','classification'),'図書館');
 assert.equal(provenanceLabel('7102','classification'),'三角点');
 assert.equal(pointProvenanceDetails({source:{provenance:{}}})[1].value,'出典情報なし');
 assert.equal(provenanceLabel('unassigned','elevationSource'),'未補完');
 for(const field of ['dataSource','classification','elevationSource'])assert.equal(provenanceValueText('unknown',field),'出典情報なし');
 assert.equal(provenanceOptionText('661','classification',2533),'[661] 神社 (2,533 件)');
 assert.equal(provenanceOptionText('dem1a_png','elevationSource',10),'[dem1a_png] DEM1A (10 件)');
 assert.equal(provenanceOptionText('all','dataSource',100),'すべて (100 件)');
 assert.deepEqual(splitOptionCount('[vector] 国土地理院：ベクトルタイル (779,713 件)'),{label:'[vector] 国土地理院：ベクトルタイル',count:'(779,713 件)'});
 assert.deepEqual(splitOptionCount('すべて'),{label:'すべて',count:''});
 assert.equal(provenanceOptionText('@has-elevation','elevationSource',20),'標高情報あり (20 件)');
 assert.equal(provenanceOptionText('@no-elevation','elevationSource',30),'標高情報なし (30 件)');
 assert.equal(matchesProvenance(point,['vector','661','dem5a_png']),true);
 assert.equal(matchesProvenance(point,['vector','662','dem5a_png']),false);
 assert.equal(matchesProvenance(point,['all','661','all']),true);
 assert.equal(matchesProvenance(point,['vector','661','dem1a_png']),false);
 for(const elevation of [null,undefined])assert.equal(matchesProvenance({source:{provenance:{}},elevation},['all','all','@no-elevation']),true);
 for(const elevation of [0,-10,870.12])assert.equal(matchesProvenance({source:{provenance:{}},elevation},['all','all','@no-elevation']),false);
 for(const elevation of [0,-10,870.12])assert.equal(matchesProvenance({source:{provenance:{}},elevation},['all','all','@has-elevation']),true);
 for(const elevation of [null,undefined,NaN,Infinity,'100'])assert.equal(matchesProvenance({source:{provenance:{elevationSource:'osm'}},elevation},['all','all','@has-elevation']),false);
 assert.equal(matchesProvenance(point,['vector','661','@has-elevation']),true);
 assert.equal(matchesProvenance(point,['natural','661','@has-elevation']),false);
 assert.equal(matchesProvenance(point,[['natural','vector'],['662','661'],['dem5a_png','dem1a_png']]),true);
 assert.equal(matchesProvenance(point,[['natural','vector'],['662'],['dem5a_png','dem1a_png']]),false);
 assert.equal(provenanceOf({source:{id:'other'},elevation:null}).elevationSource,'unknown');
 assert.deepEqual(provenanceOf({source:{id:'gsi-vector:1',type:'peak'},elevation:100}),{dataSource:'unknown',classification:'unknown',elevationSource:'unknown'});
 const osmMixed={source:{provenance:{dataSource:'osm',classification:'amenity=toilets; shop=hairdresser; amenity=toilets'}},elevation:null};
 assert.deepEqual(provenanceValues(provenanceOf(osmMixed),'classification'),['amenity=toilets','shop=hairdresser']);
 for(const value of ['amenity=toilets','shop=hairdresser'])assert.equal(matchesProvenance(osmMixed,['osm',value,'all']),true);
 assert.equal(matchesProvenance(osmMixed,['osm','amenity=restaurant','all']),false);
 assert.equal(matchesProvenance(osmMixed,['vector','amenity=toilets','all']),false);
 assert.equal(matchesProvenance(osmMixed,['all',['shop=hairdresser','amenity=restaurant'],'all']),true);
 assert.deepEqual(provenanceValues(provenanceOf(point),'classification'),['661']);
 assert.equal(pointProvenanceDetails(osmMixed)[1].value.includes('[amenity=toilets]'),true);
 const offices={source:{provenance:{dataSource:'osm',classification:'office=company; office=research; shop=books'}},elevation:10};
 assert.deepEqual(provenanceFilterValues(provenanceOf(offices),'classification'),['office=company','office=research','shop=books','office=*','shop=*']);
 assert.equal(matchesProvenance(offices,['osm','office=*','all']),true);
 assert.equal(matchesProvenance(offices,['all','shop=*','all']),true);
 assert.equal(matchesProvenance(offices,['all','amenity=*','all']),false);
 assert.equal(matchesProvenance(offices,['vector','office=*','all']),false);
 assert.equal(matchesProvenance(point,['all','office=*','all']),false);
 assert.equal(matchesProvenance(offices,['all',['amenity=*','office=*'],'@has-elevation']),true);
 assert.equal(provenanceOptionText('office=*','classification',12),'[office=*] 事務所（すべて） (12 件)');
 assert.equal(pointProvenanceDetails(offices)[1].value.includes('[office=*]'),false);
 const raw=[{id:'1',name:'男体山御本殿',latitude:36.22567,longitude:140.09854,elevationM:null,type:null,provenance:meta}];
 const text=JSON.stringify(raw);
 for(const blob of [new Blob([text]),new Blob(['\uFEFF'+text]),new Blob([zlib.gzipSync(text)])]){
  const progress=[];const entries=await readPointFile(blob,entriesFromJson,count=>progress.push(count));assert.deepEqual(progress,[0,1]);assert.equal(entries.length,1);assert.equal(entries[0].elevation,null);assert.equal(entries[0].source.type,null);assert.equal(entries[0].source.provenance.classification,'661');assert.ok(pointSearchText(entries[0]).includes('男体山御本殿'));
 }
 await assert.rejects(()=>readPointFile(new Blob([JSON.stringify([raw[0],raw[0]])])),/重複/);
 await assert.rejects(()=>readPointFile(new Blob(['{}'])),/配列|schemaVersion|schemaFormat/);
 for(const partial of [{},{dataSource:'vector'},{classification:'661'},{elevationSource:'osm'}]){const entries=await readPointFile(new Blob([JSON.stringify([{...raw[0],provenance:partial}])]));const info=provenanceOf(entries[0]);assert.equal(info.dataSource,partial.dataSource??'unknown');assert.equal(info.classification,partial.classification??'unknown');assert.equal(info.elevationSource,partial.elevationSource??'unknown');}
 for(const invalid of [{dataSource:null},{dataSource:''},{dataSource:' osm '},{dataSource:123}])await assert.rejects(()=>readPointFile(new Blob([JSON.stringify([{...raw[0],provenance:invalid}])])),/provenance/);
 assert.equal(terminated,13);
 const current={schemaFormat:'yamamuki-points',schemaVersion:6,metadata:{pointCount:1,sources:[{name:'gsi-peaks',source:'https://example.com/source',license:'PDL-1.0'}],tags:[{name:'日本百名山',nameReading:'にほんひゃくめいざん'}]},points:[{...raw[0],id:'gsi-vector:sample',relatedIds:['osm:123']}]};
 for(const blob of [new Blob([JSON.stringify(current)]),new Blob([zlib.gzipSync(JSON.stringify(current))])]){
  const entries=await readPointFile(blob);assert.equal(entries.length,1);assert.equal(entries.metadata.sources['gsi-peaks'].license,'PDL-1.0');assert.equal(entries.metadata.tags['日本百名山'].nameReading,'にほんひゃくめいざん');assert.equal(entries[0].relatedIds[0],'osm:123');
 }
 assert.equal(terminated,15);
 const lakeEntries=await readPointFile(new Blob([zlib.gzipSync(JSON.stringify(water))]));
 assert.equal(lakeEntries.metadata.schemaVersion,6);
 assert.equal(lakeEntries[0].source.provenance.elevationSource,'normal_pool');
})().catch(error=>{console.error(error);process.exitCode=1;});
"""
        rendering=page.split('function renderLargeRows(){',1)[1].split('function refreshLargeMap(){',1)[0]
        rendering='function renderLargeRows(){'+rendering
        detail='function detailHeightBounds('+page.split('function detailHeightBounds(',1)[1].split('const detailDivider=',1)[0]
        revealing='function revealRow('+page.split('function revealRow(',1)[1].split('function fitVisible()',1)[0]
        checks+=r"""
let largeMode=true,displayOrder=Array.from({length:779673},(_,i)=>i),rows=[],selectedIndex=null;const selectedIndices=new Set();
const points=displayOrder.map(i=>({pointName:String(i)}));
let created=0,rendered=[];
const table={style:{},replaceChildren(fragment){rendered=fragment.children;},setAttribute(){}};
const container={scrollTop:0,clientHeight:484,getBoundingClientRect(){return{top:0,bottom:484};},querySelector(){return{getBoundingClientRect(){return{height:44};}};}};
const document={createElement(){return{style:{},append(){},setAttribute(){}};},createDocumentFragment:()=>({children:[],append(row){this.children.push(row);}}),querySelector:selector=>selector==='.table-wrap'?container:table};
function makeTable(entries){created+=entries.length;return{firstChild:{_numberCell:{textContent:''},point:entries[0],getBoundingClientRect(){return{top:-44,bottom:0};},classList:{toggle(){}},setAttribute(){},addEventListener(){}}};}
function bindLargeRow(){} function updatePrefectures(){}
renderLargeRows();assert.ok(created<50);assert.ok(rendered.length<52);const initial=created;
renderLargeRows();assert.equal(created,initial);
revealRow(779672);assert.ok(rows[779672]);assert.ok(container.scrollTop>7900000);
container.scrollTop=4000000;renderLargeRows();assert.ok(rendered.length<52);assert.ok(Object.keys(rows).every(i=>Number(i)>300000));
container.scrollTop=8000000-440;renderLargeRows();assert.ok(rendered.length<52);assert.equal(rows[779672].point.pointName,'779672');assert.equal(rows[779672]._numberCell.textContent,'779,673');
assert.deepEqual(detailHeightBounds(800,30),{min:120,max:656});
assert.equal(clampDetailHeight(10000,detailHeightBounds(800,30)),656);
assert.equal(clampDetailHeight(0,detailHeightBounds(800,30)),120);
assert.deepEqual(detailHeightBounds(200,30),{min:102,max:102});
const fixedHeight=table.style.height;assert.equal(fixedHeight,'8000044px');
for(let i=0;i<200;i++){container.scrollTop=i%2?8000000-440:0;renderLargeRows();assert.equal(table.style.height,fixedHeight);assert.equal(container.scrollTop,i%2?8000000-440:0);assert.ok(rendered.length<50);}
container.scrollTop=4000000;renderLargeRows();assert.equal(table.style.height,fixedHeight);assert.ok(table.style.transform.startsWith('translateY('));
"""
        result=subprocess.run([shutil.which('node'),'-'],cwd=Path(__file__).resolve().parents[1],input=(provenance+labels+'const LARGE_POINT_LIMIT='+helpers+parser+rendering+revealing+detail+checks).encode('utf-8'),capture_output=True)
        self.assertEqual(result.returncode,0,result.stderr.decode('utf-8',errors='replace'))

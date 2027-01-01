"""ブラウザ版の山域・湖面・堤頂線と地点選択を確認する。"""

from pathlib import Path
import shutil
import subprocess
import unittest


class ShapeTests(unittest.TestCase):
    @unittest.skipUnless(shutil.which("node"), "Node.js が必要です")
    def test_shapes(self):
        root = Path(__file__).resolve().parents[1]
        page = (root / "viewer.html").read_text(encoding="utf-8")
        functions = page[page.index("const pointShapes="):page.index("function refreshMarkerSizes(")]
        functions += next(line for line in page.splitlines() if line.startswith("function ringContains(")) + "\n"
        checks = r"""
const assert=require('node:assert/strict');
const fs=require('node:fs');
const selectedIndices=new Set(),visible=new Set(),toggle={checked:true},legend={};
let selected=-1;
const document={getElementById:id=>id==='shape-legend'?legend:toggle};
const rowVisible=i=>i!==1,selectRow=i=>{selected=i;},revealRow=()=>{};
const map={getBounds:()=>({intersects:()=>true}),hasLayer:x=>visible.has(x)};
class Layer {
  constructor(coords){this.coords=coords;}
  bindTooltip(fn){this.tooltip=fn;}
  on(event,fn){this.click=fn;}
  getBounds(){return {};}
  setStyle(style){this.style=style;}
  addTo(){visible.add(this);return this;}
  bringToBack(){return this;}
  remove(){visible.delete(this);}
}
class Polygon extends Layer {}
const L={Polygon,polygon:coords=>new Polygon(coords),polyline:coords=>new Layer(coords)};
const ring=[[130,30],[131,30],[131,31],[130,30]],hole=[[130.5,30.1],[130.8,30.1],[130.8,30.2],[130.5,30.1]];
let points=[{type:'Polygon',coordinates:[ring,hole]},{type:'LineString',coordinates:ring.slice(0,2)},null]
  .map(labelGeometry=>({source:{labelGeometry}}));
resetPointShapes();refreshPointShapes();
assert.equal(visible.size,2);
const lake=pointShapes.get(0),dam=pointShapes.get(1);
assert.equal(lake.coords.length,2);assert.equal(lake.style.fillRule,'evenodd');
assert.deepEqual(dam.coords,[[30,130],[30,131]]);assert.equal(dam.style.fill,false);
assert.equal(dam.style.color,'#858d96');
lake.click();assert.equal(selected,0);selectedIndices.add(0);refreshPointShapes();
assert.equal(lake.style.color,'#c02575');
toggle.checked=false;refreshPointShapes();assert.equal(visible.size,0);
assert.equal(shapeCoordinates({type:'Polygon',coordinates:[ring.slice(0,3)]}),null);
assert.equal(shapeCoordinates({type:'LineString',coordinates:[[1,2],[3,99]]}),null);
points=JSON.parse(fs.readFileSync('gsi-lakes-dams/gsi-lakes-dams-source.json','utf8')).points.map(source=>({source}));
resetPointShapes();assert.equal(pointShapes.size,points.length);
toggle.checked=true;
points=JSON.parse(fs.readFileSync('mountain-areas/mountain-areas.json','utf8')).points.map(source=>({source,pointName:source.name})).reverse();
resetPointShapes();refreshPointShapes();
assert.equal(pointShapes.size,points.length);
const indexOf=name=>points.findIndex(p=>p.pointName===name);
const island=indexOf('小笠原諸島'),alps=indexOf('北アルプス'),child=indexOf('白馬連峰');
assert.ok(pointShapes.get(island) instanceof Polygon);
assert.ok(pointShapes.get(island).coords.length>1);
assert.deepEqual(pointShapes.get(island).coords[0][0][0],points[island].source.boundary.coordinates[0][0][0].slice().reverse());
assert.equal(pointShapes.get(alps).style.color,'#008589');
assert.ok([...pointShapes.keys()].indexOf(alps)>[...pointShapes.keys()].indexOf(child));
const expected=['北アルプス','後立山連峰','白馬連峰'];
assert.deepEqual(areaPath(points[child]).map(p=>p.pointName),expected);
assert.deepEqual(areaPath({source:{type:'peak'},longitude:137.7586,latitude:36.7586}).map(p=>p.pointName),expected);
assert.deepEqual(areaPath({source:{type:'peak'},longitude:138.7274,latitude:35.3606}).map(p=>p.pointName),['富士山']);
// 無意根山は余市三山の範囲外。
assert.deepEqual(areaPath({source:{type:'peak'},longitude:141.040671,latitude:42.930775}),[]);
let fits=0;
map.fitBounds=()=>{fits++;};
pointShapes.get(child).click();
assert.equal(selected,child);
assert.equal(fits,1);
assert.equal(shapeCoordinates({type:'MultiPolygon',coordinates:[[]]}),null);
assert.equal(shapeCoordinates({type:'MultiPolygon',coordinates:[[[[0,0],[1,0],[1,1],[0,1]]]]}),null);
points=[];resetPointShapes();assert.equal(pointShapes.size,0);assert.equal(legend.hidden,true);
"""
        result = subprocess.run(["node", "-"], input=functions+checks, cwd=root, text=True,
                                encoding="utf-8", capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)

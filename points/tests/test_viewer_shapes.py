"""ブラウザ版の湖面・堤頂線と地点選択を確認する。"""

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
points=[];resetPointShapes();assert.equal(pointShapes.size,0);assert.equal(legend.hidden,true);
"""
        result = subprocess.run(["node", "-"], input=functions+checks, cwd=root, text=True,
                                encoding="utf-8", capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)

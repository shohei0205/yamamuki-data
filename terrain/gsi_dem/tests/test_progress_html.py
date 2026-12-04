from pathlib import Path
import importlib.util,unittest
path=Path(__file__).parents[1]/'scripts'/'progress_html.py'
spec=importlib.util.spec_from_file_location('progress_html',path)
module=importlib.util.module_from_spec(spec);spec.loader.exec_module(module)
class ProgressTests(unittest.TestCase):
 def render(self,p,stamp=1795480000,previous=None):return module.current_detail(p,stamp,previous,stamp)
 def test_saved_identity_uses_tile_counts(self):
  text,_=self.render(dict(stage='verify-saved-identity',z=12,done=75,total=100))
  self.assertIn('75.00%',text);self.assertIn('75 / 100 タイル',text);self.assertIn('保存曲面の同一性検証',text)
 def test_local_certification_uses_input_counts(self):
  text,_=self.render(dict(stage='certify-local',z=13,input=75,inputs=100,pass_=1))
  self.assertIn('75.00%',text);self.assertIn('75 / 100 件',text);self.assertIn('局所誤差検証・修正',text)
  self.assertNotIn('0時間00分00秒',text)
 def test_shape_pass_resets_speed(self):
  p=dict(stage='fixed-shape-audit',z=13,done=75,total=100,**{'pass':4})
  text,old=self.render(p);self.assertIn('第4巡目',text)
  text,old=self.render(dict(p,done=80),1795480010,old);self.assertIn('0.5 領域/秒',text)
  text,_=self.render(dict(p,done=90,**{'pass':5}),1795480020,old);self.assertIn('更新待ち',text)
 def test_pruning_keeps_candidate_units_and_elapsed(self):
  text,_=self.render(dict(stage='prune-parallel',done=20,total=100,accepted=4,profile=dict(elapsed_seconds=10)))
  self.assertIn('20.00%',text);self.assertIn('20 / 100 点',text);self.assertIn('2.0 候補/秒',text)
 def test_unknown_total_is_indeterminate(self):
  text,_=self.render(dict(stage='fit',inputs=100))
  self.assertIn('計測中',text);self.assertNotIn('0.00%',text);self.assertNotIn('value=',text)
 def test_completion_without_counters_is_full(self):
  text,_=self.render(dict(stage='complete',complete=True))
  self.assertIn('100.00%',text);self.assertIn('max="1" value="1"',text)
 def test_completed_count_is_clamped(self):
  text,_=self.render(dict(stage='audit',done=110,total=100))
  self.assertIn('100.00%',text);self.assertIn('100 / 100 件',text)
 def test_nested_certification_is_not_a_new_overall_pass(self):
  timings={'certify-13':{'ok':True}}
  p=module.decorate_progress(dict(stage='certify',z=13,**{'pass':1}),timings,{})
  title=module.stage_title(p)
  self.assertIn('工程4/4',title);self.assertIn('再検証内 第1巡目',title)
  self.assertIn('親の巡回番号は未記録',title)
 def test_explicit_parent_pass_is_preserved(self):
  p=module.decorate_progress(dict(stage='certify-local',z=13,phase='fixed-shape',shape_pass=7,**{'pass':1}),{}, {})
  title=module.stage_title(p)
  self.assertIn('形状監査 第7巡目',title);self.assertIn('再検証内 第1巡目',title)
 def test_observed_history_keeps_shape_and_child_passes(self):
  p=dict(stage='fixed-shape-audit',z=13,done=90,total=100,**{'pass':7})
  history=module.observe_progress({},p,1795480000)
  child=module.decorate_progress(dict(stage='certify',z=13,done=1,total=100,**{'pass':1}),{'certify-13':{'ok':True}},history)
  history=module.observe_progress(history,child,1795480010)
  text,_=self.render(child)
  self.assertIn('直前に観測した形状監査は第7巡目',text)
  self.assertNotIn('形状監査 第1巡目',text)
  self.assertEqual(len(history['events']),2)
  module.observe_progress(history,dict(child,done=20),1795480020)
  self.assertEqual(len(history['events']),2)
  self.assertIn('形状監査 第7巡目',module.history_detail(history))
 def test_initial_certification_is_the_third_step(self):
  p=module.decorate_progress(dict(stage='certify',z=13,**{'pass':1}),{}, {})
  self.assertIn('工程3/4',module.stage_title(p))
 def test_actual_parallel_jobs_are_separate_from_thread_setting(self):
  text,_=self.render(dict(stage='prune-parallel',done=20,total=100,workers=10,lanes=10,parallel_jobs=2,mean_parallel_jobs=1.75,blocked_lanes=8,refill_batches=3))
  self.assertIn('2 ジョブ / 10 スレッド',text)
  self.assertIn('1.75 ジョブ/バッチ',text)
  self.assertIn('停止レーンの救済実行',text)
 def test_shape_audit_and_repairs_have_separate_timings(self):
  text,_=self.render(dict(stage='fixed-shape-audit',done=20,total=100,profile=dict(audit_seconds=10,repair_seconds=3,audited_inputs=256,reused_inputs=900)))
  self.assertIn('形状の並列監査',text);self.assertIn('突起の再確認・補修',text)
  self.assertIn('形状監査した領域（延べ）',text);self.assertIn('256',text)
  self.assertIn('合格記録で省略（延べ）',text);self.assertIn('900',text)
if __name__=='__main__':unittest.main()
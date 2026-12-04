import json,sqlite3,time,html,os
from pathlib import Path
from datetime import datetime
import argparse

STAGE_NAMES = {
 'prune-parallel':'制御点の並列削減', 'prune-reorder':'削減候補の整理',
 'fit':'標高誤差調整', 'fit-batch':'標高誤差調整', 'audit':'誤差検証',
 'certify-local':'局所誤差検証・修正', 'fixed-shape-audit':'形状監査・修正',
 'verify-inputs':'入力検証', 'check-inputs':'入力検証', 'check-raw-dem':'原標高検証',
 'smooth-national-dem':'全国標高の平滑化', 'complete':'完了',
 'angle-prune':'三角形の角度調整', 'certify':'誤差・角度の検証',
 'certify-repair':'誤差検証の修復', 'certify-pages':'領域別の誤差検証',
 'pack':'タイルの格納', 'seed-fixed-features':'固定特徴点の準備',
 'seed-fixed-reference':'参照点の準備', 'seed-global':'初期制御点の準備',
 'fit-verify-seed':'初期制御点の検証', 'verify-saved-dem':'保存済み標高の検証', 'verify-saved-identity':'保存曲面の同一性検証',
 'initialized':'初期化', 'prepared':'準備完了', 'paused-error':'停止・エラー',
}

CERTIFY_STAGES={'certify','certify-local','certify-repair','certify-pages','angle-prune'}

def decorate_progress(progress,timings,history):
 p=dict(progress);z=p.get('z');stage=p.get('stage')
 # 新生成器の明示記録を優先。既存生成器は最初の検証完了記録から親工程を識別する。
 shape=p.get('phase')=='fixed-shape' or stage=='fixed-shape-audit' or (
  stage in CERTIFY_STAGES and timings.get(f'certify-{z}',{}).get('ok')
  and not timings.get(f'fixed-shape-{z}',{}).get('ok'))
 p['_shape_phase']=bool(shape)
 if shape and 'shape_pass' not in p:
  p['_last_shape_pass']=history.get('shape_passes',{}).get(str(z))
 return p

def stage_title(progress):
 stage=progress.get('stage');number=progress.get('pass')
 title=STAGE_NAMES.get(stage,stage or '確認中')
 if progress.get('_shape_phase') or progress.get('phase')=='fixed-shape' or stage=='fixed-shape-audit':
  if stage=='fixed-shape-audit':return f'工程4/4：形状監査 第{number}巡目' if number is not None else '工程4/4：形状監査'
  parent=progress.get('shape_pass')
  parent_text=f'形状監査 第{parent}巡目' if parent is not None else '形状監査（親の巡回番号は未記録）'
  return f'工程4/4：{parent_text} → {title}'+(f'【再検証内 第{number}巡目】' if number is not None else '')
 prefix='工程3/4：' if stage in CERTIFY_STAGES else ('工程2/4：' if stage in {'prune-parallel','prune-reorder'} else ('工程1/4：' if stage in {'fit','fit-batch'} else ''))
 return prefix+title+(f'【この工程内 第{number}巡目】' if number is not None else '')

def observe_progress(history,progress,stamp):
 history.setdefault('started_at',stamp);history.setdefault('shape_passes',{});events=history.setdefault('events',[])
 if progress.get('stage')=='fixed-shape-audit' and 'pass' in progress:
  history['shape_passes'][str(progress.get('z'))]=progress['pass']
 if 'shape_pass' in progress:history['shape_passes'][str(progress.get('z'))]=progress['shape_pass']
 group='certify' if progress.get('stage') in CERTIFY_STAGES else progress.get('stage')
 key=[progress.get('z'),bool(progress.get('_shape_phase')),group,progress.get('shape_pass'),progress.get('pass')]
 done=progress.get('done',progress.get('input'))
 reset=key==history.get('key') and isinstance(done,(int,float)) and isinstance(history.get('done'),(int,float)) and done<history['done']
 if key!=history.get('key') or reset:
  events.append(dict(at=stamp,title=stage_title(progress),z=progress.get('z'),reset=reset))
  del events[:-256]
 history['key']=key;history['done']=done
 return history

def history_detail(history):
 rows=''
 for event in reversed(history.get('events',[])[-30:]):
  stamp=datetime.fromtimestamp(event['at']).astimezone().strftime('%m-%d %H:%M:%S')
  note='（処理件数のリセットを観測）' if event.get('reset') else ''
  rows+=f'<tr><td>{stamp}</td><td>z{event.get("z","—")} {html.escape(event["title"])}{note}</td></tr>'
 return '<section><h2>工程・巡回の遷移履歴</h2><p><small>この表示機能で観測した履歴（最新30件）。追加前・更新間隔中の遷移は含まれません。巡回番号は工程ごとの番号で、z13全体の通算ではありません。</small></p><table><tr><th>記録時刻</th><th>工程・巡回</th></tr>'+rows+'</table></section>'

def duration(seconds):
 h,r=divmod(max(0,int(seconds)),3600);m,sec=divmod(r,60)
 return f'{h}時間{m:02}分{sec:02}秒'

def current_detail(progress, stamp, previous, now):
 pruning=progress.get('stage')=='prune-parallel'
 tiles=progress.get('stage')=='verify-saved-identity'
 unit='候補/秒' if pruning else ('タイル/秒' if tiles else '領域/秒')
 noun='候補' if pruning else ('タイル' if tiles else '領域')
 count_unit='点' if pruning else ('タイル' if tiles else '件')
 done=progress.get('done',progress.get('input'))
 total=progress.get('total',progress.get('inputs'))
 known=isinstance(done,(int,float)) and isinstance(total,(int,float)) and total>0
 if known:done=max(0,min(done,total))
 key=(progress.get('stage'),progress.get('z'),progress.get('pass'),total)
 rate=None
 if known and previous and key==previous['key'] and stamp>previous['stamp'] and done>=previous['done']:
  rate=(done-previous['done'])/(stamp-previous['stamp'])
 if known and (not previous or key!=previous['key'] or stamp>previous['stamp']):
  previous=dict(key=key,stamp=stamp,done=done)
 profile=progress.get('profile',{})
 elapsed=profile.get('elapsed_seconds',progress.get('pass_seconds'))
 average=done/elapsed if known and isinstance(elapsed,(int,float)) and elapsed>0 else None
 speed=rate if rate is not None else average
 eta=duration((total-done)/speed) if known and speed is not None and speed>0 else '算出待ち'
 percent=f'{100*done/total:.2f}%' if known else ('100.00%' if progress.get('complete') else '計測中')
 bar=f'max="{total}" value="{done}"' if known else ('max="1" value="1"' if progress.get('complete') else '')
 title=html.escape(stage_title(progress))
 detail=f'<section><h2>現在の工程：z{progress.get("z","—")} {title}</h2><div style="font-size:32px;font-weight:bold;color:#167767">{percent}</div><progress style="width:100%;height:24px" {bar}></progress><table>'
 metrics=[(f'処理済み{noun}',f'{done:,} / {total:,} {count_unit}' if known else '未計測'),(f'残り{noun}',f'{total-done:,} {count_unit}' if known else '未計測')]
 if progress.get('_shape_phase') and progress.get('stage')!='fixed-shape-audit':
  parent=progress.get('shape_pass');last=progress.get('_last_shape_pass')
  metrics.append(('親工程の巡回',f'形状監査 第{parent}巡目' if parent is not None else (f'直前に観測した形状監査は第{last}巡目。現在の親番号は生成器が未記録' if last is not None else '現行生成器は再検証中に形状監査の巡回番号を記録しない')))
 for field,label in [('accepted','削減した制御点'),('changes','修正件数'),('recertifications','再検証件数'),('verifiedInputs','検証済み領域'),('added','追加した制御点')]:
  if field in progress:metrics.append((label,f'{progress[field]:,}'))
 if 'reused_inputs' in profile:metrics.append(('合格記録で省略（延べ）',f'{profile["reused_inputs"]:,}'))
 if 'audited_inputs' in profile:metrics.append(('形状監査した領域（延べ）',f'{profile["audited_inputs"]:,}'))
 metrics += [('工程の経過時間',duration(elapsed) if isinstance(elapsed,(int,float)) else '生成器が未記録'),('累計平均速度',f'{average:,.1f} {unit}' if average is not None else '未計測'),('直近の速度',f'{rate:,.1f} {unit}' if rate is not None else '更新待ち'),('この工程の残り目安',eta)]
 if 'workers' in progress:metrics.append(('並列実行',f'{progress["workers"]} スレッド / {progress.get("lanes","—")} レーン'))
 if 'parallel_jobs' in progress:metrics.append(('直近の並列評価',f'{progress["parallel_jobs"]} ジョブ / {progress.get("workers","—")} スレッド'))
 if 'mean_parallel_jobs' in progress:metrics.append(('平均の並列評価',f'{progress["mean_parallel_jobs"]:.2f} ジョブ/バッチ'))
 if 'blocked_lanes' in progress:metrics.append(('領域外候補で停止中のレーン',str(progress['blocked_lanes'])))
 if 'refill_batches' in progress:metrics.append(('停止レーンの救済実行',f'{progress["refill_batches"]:,} 回'))
 metrics.append(('生成器の最終進捗記録',datetime.fromtimestamp(stamp).astimezone().strftime('%Y-%m-%d %H:%M:%S')+f'（{max(0,now-stamp):.0f}秒前）'))
 for label,value in metrics:detail+=f'<tr><th>{label}</th><td>{value}</td></tr>'
 detail+='</table><p><small>割合は表示中の内部工程・巡回だけの進捗です。レベル全体の進捗ではありません。形状補修 → 誤差・角度の再検証 → 形状の再監査を、両方の条件を満たすまで繰り返します。必要な巡回数は未定で、残り時間も現在の走査だけの目安です。</small></p>'
 detail+='<details><summary>処理時間の内訳・メモリ</summary><table>'
 for field,label in [('prepare_seconds','準備'),('restore_seconds','復元'),('evaluate_seconds','誤差評価'),('audit_seconds','形状の並列監査'),('repair_seconds','突起の再確認・補修'),('save_seconds','保存'),('sync_seconds','同期')]:
  if field in profile:detail+=f'<tr><th>{label}</th><td>{duration(profile[field])}</td></tr>'
 for field,label in [('peak_private_bytes','最大プライベートメモリ'),('peak_working_set_bytes','最大物理メモリ'),('last_free_disk_bytes','最終確認時のディスク空き')]:
  value=progress.get('resources',{}).get(field)
  if value is not None:detail+=f'<tr><th>{label}</th><td>{value/1024**3:.2f} GiB</td></tr>'
 return detail+'</table></details></section>',previous

def main():
 parser=argparse.ArgumentParser(description='全国地形生成の進捗HTMLを更新する')
 parser.add_argument('--job-root',type=Path,required=True)
 parser.add_argument('--prepared',default='run-unlimited')
 parser.add_argument('--once',action='store_true')
 args=parser.parse_args()
 root=args.job_root.resolve()
 previous=None
 history_path=root/'progress-history.json'
 try:history=json.loads(history_path.read_text(encoding='utf-8'))
 except (OSError,ValueError):history={}
 while True:
  try:
   state=json.loads((root/'job-status.json').read_text(encoding='utf-8-sig'))
   c=sqlite3.connect('file:'+(root/args.prepared/'work.sqlite3').as_posix()+'?mode=ro',uri=True,timeout=2)
   stages={n:json.loads(d) for n,d in c.execute('select name,details from stages')};c.close()
   progress_path=root/args.prepared/'progress.json'
   progress=json.loads(progress_path.read_text(encoding='utf-8-sig'))
   try:timings=json.loads((root/args.prepared/'timings.json').read_text(encoding='utf-8-sig'))
   except (OSError,ValueError):timings={}
   progress=decorate_progress(progress,timings,history)
   history=observe_progress(history,progress,progress_path.stat().st_mtime)
   history_path.write_text(json.dumps(history,ensure_ascii=False,indent=2),encoding='utf-8')
   rows=''
   for z in range(13,5,-1):
    status='待機';detail=''
    for prefix,label in [('fit','標高誤差調整 完了'),('prune-queue','制御点削減中'),('prune','制御点削減 完了'),('certify','誤差検証 完了'),('shape','形状検証 完了')]:
     if f'{prefix}-{z}' in stages:status=label
    if progress.get('z')==z and not progress.get('complete'):status=html.escape(stage_title(progress))+' 実行中'
    fit=stages.get(f'fit-{z}',{})
    if 'max' in fit:detail=f"最大誤差 {fit['max']:.3f} m"
    rows+=f'<tr><th>z{z}</th><td>{status}</td><td>{detail}</td></tr>'
   now=datetime.now().astimezone().strftime('%Y-%m-%d %H:%M:%S %Z')
   stage='完了' if state.get('complete') else {'generate':'全国生成中','failed':'停止・エラー'}.get(state.get('stage'),state.get('stage','確認中'))
   doc='<!doctype html><html lang="ja"><meta charset="utf-8"><meta http-equiv="refresh" content="10"><title>全国地形データ 生成進捗</title><style>body{font:16px system-ui;background:#eef4f3;color:#183733;max-width:1000px;margin:40px auto;padding:0 24px}section{background:white;border-radius:14px;padding:24px;margin:20px 0}table{width:100%;border-collapse:collapse}td,th{text-align:left;padding:14px;border-bottom:1px solid #dde7e4}h1{font-size:28px}pre{white-space:pre-wrap;overflow-wrap:anywhere}small{color:#56716a}</style><h1>全国地形データ 生成進捗</h1>'
   doc+=f'<small>情報取得：{now} ／ 情報は10秒間隔、画面は10秒間隔で更新</small><section><h2>{html.escape(stage)}</h2><p>固定係数 1 ／ z6〜z13 ／ 頂点数の固定上限なし</p><p>三地域の事前検証：{('完了' if (root/args.prepared/'ready.json').exists() else '未確認')}</p><p>全国の平滑化済み標高SQLite：{('生成済み' if (root/'smoothed-dem/smoothed-dem.work.sqlite3').exists() else '未確認')}</p></section><section><table><tr><th>レベル</th><th>処理状況</th><th>記録済み情報</th></tr>{rows}</table><p><small>現在の処理段階は進捗記録から表示。進捗率は下の「現在の工程」を参照してください。</small></p></section>'
   doc+='<section><h2>配布用SQLite</h2><p>'+('生成済み' if (root/'gsi-terrain.sqlite3').exists() else '未生成。全国生成後に変換・検証します。')+'</p><pre>'+html.escape(state.get('error',''))+'</pre></section>'
   doc+='<section><details><summary>処理の詳細</summary><pre>'+html.escape(json.dumps(dict(state=state,stages=stages),ensure_ascii=False,indent=2))+'</pre></details></section></html>'
   detail,previous=current_detail(progress,progress_path.stat().st_mtime,previous,time.time())
   doc=doc.replace('<section><h2>配布用SQLite</h2>',detail+history_detail(history)+'<section><h2>配布用SQLite</h2>')
   tmp=root/'progress.tmp.html';tmp.write_text(doc,encoding='utf-8');os.replace(tmp,root/'progress.html')
  except Exception as e:
   (root/'progress-html-error.log').write_text(str(e),encoding='utf-8')
   if args.once:raise
  if args.once:break
  time.sleep(10)

if __name__=='__main__':
 main()

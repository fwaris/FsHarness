from pathlib import Path
import json
from collections import Counter
run='a87d8d68-bbed-4c17-8330-8930d6a8e0d8'
f=Path('C:/Users/Faisa/AppData/Local/Axol.Controller/diagnostics/desktop.jsonl')
items=[]
for p in (f.with_suffix('.jsonl.1'),f):
 for s in p.open(encoding='utf-8-sig',errors='replace'):
  if run not in s:continue
  try:x=json.loads(s)['entry']
  except:continue
  items.append(x)
tr=[x for x in items if x['category']=='robot.trace']
print('trace',Counter(x['event'] for x in tr))
for x in [x for x in tr if any(k in x['event'] for k in ['hold','stop','failure','start','end','finish','reject','complete'])][-8:]:
 print(x['at'],x['event'],str(x['fields'].get('details',{}))[:490])
for event in ['source_progress','handoff','buffer_underrun']:
 x=next((x for x in reversed(tr) if x['event']==event),{})
 print(event,str(x.get('fields',{}).get('details',{}))[:1500])
for key in ['accepted_rows','executed_rows']:
 print(key,Counter(x['fields']['details'].get(key) for x in tr if x['event']=='source_progress'))
groups={}
for x in tr:
 if x['event']!='source_progress':continue
 v=x['fields']['details']
 groups[v['plan_id']]=v
pairs=[]
for v in groups.values():
 p=Path('D:/s/diagnostics/axol-cycles')/v['observation_id']/'trajectory.json'
 if p.exists():
  rows=json.loads(p.read_bytes())['rows'];close=next((i for i,q in enumerate(rows) if q[15]<.9),None)
  pairs.append((v['first_source_index'],v['accepted_rows'],v['executed_rows'],close))
print('start / accepted / most recent executed / first jaw<.9 (zero-based)',pairs)



exec(open('temp/track-pink.py').read().split("print('prompt'")[0])
sys.path.insert(0,'D:/s/repos/axol-controller')
from policy.cartesian_contract import absolute
rows=[];anchors=[];jaws=[];uploads=[];bad=[];last=None
for o,d,a,w,u,r,i in data:
 cp=read(d/'prediction.json').get('cartesian')
 if cp:
  anchor=np.array(cp['anchor']); f=absolute(anchor,np.array(cp['actions']))[0]-anchor
  rows.append(f[[0,1,2,10,11,12]]*1000);anchors.append(anchor[[0,1,2,10,11,12]]*1000);jaws.append(o['state'][7::8])
 if u.get('uploaded'):uploads.append(d.name)
 if r:bad.append(r.get('reason',''))
 last=d
print('run',run,'dirs/pred/upload',len(data),len(rows),len(uploads),'observed seconds',round(data[-1][0]['seen']-data[0][0]['seen'],1),'last',last.name)
if rows:
 print('first targets median mm',np.round(np.median(rows,axis=0),1),'negative x count',np.sum(np.array(rows)[:,[0,3]]<0,axis=0),'measured displacement',np.round(anchors[-1]-anchors[0],1),'jaw range',np.min(jaws,axis=0).round(3),np.max(jaws,axis=0).round(3))
print('rejections',Counter(bad))
p=Path('C:/Users/Faisa/AppData/Local/Axol.Controller/diagnostics/desktop.jsonl')
events=[]; terminal=[]
for f in [p.with_suffix('.jsonl.1'),p]:
 for line in f.open(encoding='utf-8-sig',errors='replace'):
  if run not in line:continue
  try:x=json.loads(line)['entry']
  except ValueError:continue
  events.append((x['category'],x['event']))
  if x['event'] in ['task_failed','task_completed','stop','task_stopped','task_finished']: terminal.append((x['at'],x['event'],x['fields']))
print('robot',Counter(k[1] for k in events if k[0]=='robot.trace'),'terminal',str(terminal)[-550:])

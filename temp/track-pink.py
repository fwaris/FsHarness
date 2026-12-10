import json,sys,time
from pathlib import Path
from collections import Counter
import numpy as np
root=Path("D:/s/diagnostics/axol-cycles")
run="a87d8d68-bbed-4c17-8330-8930d6a8e0d8"
def read(p):
 try:return json.loads(p.read_bytes())
 except (OSError,ValueError):return {}
data=[]
for d in sorted((v for v in root.iterdir() if v.is_dir() and time.time()-v.stat().st_mtime<3600),key=lambda v:v.stat().st_ctime):
 i=read(d/'input.json');obs=i.get('observation',{});a=obs.get('planning_context',{}).get('request',{}).get('action',{})
 if a.get('run_id')!=run:continue
 w=read(d/'workstation-planning.json');u=read(d/'upload.json');r=read(d/'rejection.json')
 data.append((obs,d,a,w,u,r,i))
print('prompt', data[0][6]['prompt'][:1500])
print('n',len(data),'uploads',sum(bool(e[4].get('uploaded')) for e in data),'reasons',Counter(e[5].get('reason') for e in data if e[5]),'age(last)',round(time.time()-data[-1][1].stat().st_mtime,1))
for j in [0,-1]:
 o,d,a,_,_,_,_=data[j];print(d.name,round(o['seen']-data[0][0]['seen'],1),'remain',a.get('task_remaining_s'),'state',np.round(o['state'],3))
for e in data[-5:]:print(e[1].name, e[4].get('uploaded'),str(e[5].get('reason'))[:100])
for k in ['ik_and_retarget_ms','planning_ms']:
 vals=[x[3]['timings'][k] for x in data if k in x[3].get('timings',{})]
 if vals:print(k,np.round(np.percentile(vals,[50,95]),1))
import tempfile
r=Path('D:/s/repos/axol-controller')
sys.path.insert(0,str(r/'robot'))
from arm_model import Model
with tempfile.TemporaryDirectory() as tmp:
 p=Path(tmp)/'robot.urdf'
 p.write_bytes(json.loads(read(r/'tests/Axol.Motion.Tests/sdk-0237-motion-profile.json')['definition'])['urdf'].encode())
 m=Model(p)
 def hands(o):
  q=o['state'];return np.asarray(m.tips(q[:7]+q[8:15]))
 xyz=np.array([hands(x[0]) for x in data])
 print('model matches',m.id==data[-1][0]['model_id'],'tip displacement mm xyz',np.round((xyz[-1]-xyz[0])*1000,1).tolist(),'max left/right displacement mm',np.round(np.linalg.norm(xyz-xyz[0],axis=2).max(axis=0)*1000,1))
 print('first,last images',data[0][1]/'prepared.png',data[-1][1]/'prepared.png')
 print('gripper bounds',np.round(np.array([x[0]['state'][7::8] for x in data]).min(axis=0),3),np.round(np.array([x[0]['state'][7::8] for x in data]).max(axis=0),3))
pred=[np.array(p['actions']) for e in data if (p:=read(e[1]/'prediction.json')) and 'actions' in p]
rows=np.concatenate(pred)
print('raw predictions',len(pred),'right jaw below .95',sum(rows[:,19]<.95),'of',len(rows),'right jaw min',float(np.min(rows[:,19])),'left/right median translation magnitude mm',np.round(np.median([np.linalg.norm(rows[:,0:3],axis=1),np.linalg.norm(rows[:,10:13],axis=1)],axis=1)*1000,1))
for e in data:
 if e[4].get('uploaded'):
  t=read(e[1]/'trajectory.json')
  v=np.array(t['rows'])
  print('last uploads',str(e[0]['seen']),str(v.shape),np.round(v[:,[7,15]].min(0),3),np.round(v[0,[7,15]],3))
acc=[(e,np.array(read(e[1]/'trajectory.json')['rows'])) for e in data if e[4].get('uploaded')]
print('right target first row min/max', min(v[0,15] for e,v in acc),max(v[0,15] for e,v in acc),'chunks requesting right jaw <.9 later',sum(np.any(v[1:,15]<.9) for e,v in acc),'/',len(acc))




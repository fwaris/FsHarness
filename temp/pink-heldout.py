import importlib.util,contextlib,io,hashlib,json
from pathlib import Path
import numpy as np
s=importlib.util.spec_from_file_location('policy_replay','temp/pink-study.py')
pr=importlib.util.module_from_spec(s);s.loader.exec_module(pr)
from policy.cartesian_contract import absolute,unpack
pr.sys.path.insert(0,str(pr.repo/'robot'))
from arm_model import Model
from training.evaluate import prompt
folder=Path('D:/s/models/axol-cartesian-experiment/evaluation/heldout-1000-v2'); cases=pr.load(folder/'cases.json')
dataset=Path('D:/s/datasets/axol-cartesian-v1')
manifest=pr.load(dataset/'manifest.json')
m=Model(pr.repo/'training/geometry/axol-runtime-sdk-0.2.37.urdf')
scores=[];labelerr=[];future=[]
def metrics(v,y):
 dif=np.linalg.norm((v-y)[:,[0,1,2,10,11,12]].reshape(32,2,3),axis=-1)*1000
 a,b=unpack(v)[0][:,:,:3,:3],unpack(y)[0][:,:,:3,:3]
 angle=np.rad2deg(np.arccos(np.clip(((a*b).sum(axis=(-2,-1))-1)/2,-1,1)))
 return dict(pos_mm=dif.mean(),first_mm=dif[0].mean(),last_mm=dif[-1].mean(),orientation_deg=angle.mean(),jaw_mae=np.abs(v[:,[9,19]]-y[:,[9,19]]).mean())
for n,c in enumerate(cases):
 assert c['episode'] in manifest['split']['test']
 img=folder/c['image'];assert hashlib.sha256(img.read_bytes()).hexdigest()==c['image_sha256']
 work=pr.out/('case%02d'%n); work.mkdir(exist_ok=True); (work/'prepared.png').write_bytes(img.read_bytes());pr.source=work
 a=np.array(c['tool_state']);y=np.array(c['expected_tools']);pr.extra.update(axol_state=a.tolist(),axol_observation_id=c['id'],axol_capture_time_s=c['capture_time_s'])
 state=np.repeat(a[None,:],32,axis=0); scores.append(dict(case=n,policy='hold',**metrics(state,y)))
 pack=np.load(dataset/'episodes'/('%06d.npz'%c['episode']));idx=c['frame']+np.arange(32)*4
 assert np.allclose(pack['action'][idx],y)
 future.append(metrics(pack['state'][idx],y)['pos_mm'])
 for native,ref in zip([c['state']]+c['expected_joints'],[a]+list(y)):
  q=list(native); frames=m.transforms(q[:7]+q[8:15])
  for j,side in [(0,'left'),(10,'right')]:
   f=frames[side+'_gripper'];labelerr.append(np.max(np.abs(np.r_[f[:3,3],f[:3,0],f[:3,1],q[7 if j==0 else 15]]-ref[j:j+10])))
 for tag,command in [('matched',c['instruction']),('swapped',cases[(n+1)%len(cases)]['instruction'])]:
  with contextlib.redirect_stdout(io.StringIO()):
   pred=pr.infer('case%02d-%s'%(n,tag),prompt(command,'cartesian'))
  scores.append(dict(case=n,policy=tag,**metrics(absolute(a,pred),y)))
 print('case',n,'ok',flush=True)
print('max label diff',max(labelerr),'avg measured-vs-command pos mm',np.mean(future))
for policy in ['matched','swapped','hold']:
 v=[k for k in scores if k['policy']==policy];print(policy,{key:round(np.mean([k[key] for k in v]),3) for key in ['pos_mm','first_mm','last_mm','orientation_deg','jaw_mae']})
ma=np.array([s['pos_mm'] for s in scores if s['policy']=='matched'])
for other in ['hold','swapped']:
 print('matched beats',other,int(np.sum(ma<np.array([s['pos_mm'] for s in scores if s['policy']==other]))))
(pr.out/'heldout-scores.json').write_text(json.dumps(dict(scores=scores,max_label_difference=float(max(labelerr)),measured_vs_command_mm=future),indent=2))

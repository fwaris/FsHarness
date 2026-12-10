import json,numpy as np
from pathlib import Path
base=Path('D:/s/diagnostics/axol-cycles')
spec=json.loads(Path('D:/s/repos/axol-controller/src/Axol.Client/Assets/training-ready-pose.json').read_bytes())
i=json.loads((base/'1a228e8d-7dfb-420e-8182-837f3eac33ef/input.json').read_bytes())['observation'];mid=i['model_id']
goals={k:spec[k][mid] for k in ['table_ready_by_model','table_ready_splayed_by_model']}
print([(k,str(v)[:300]) for k,v in goals.items()])
for k,l in spec['table_ready_full_arm_levels'][mid].items():
 for j,v in enumerate(l):goals[f'{k}-{j}']=v
def closest(obs):
 q=np.delete(obs['state'],[7,15]);return min((float(np.abs(q-np.array(v)).max()),k) for k,v in goals.items())
print('pink',closest(i),'degrees',np.rad2deg(closest(i)[0]))
hits=[]
for d in base.iterdir():
 try:
  obs=json.loads((d/'input.json').read_bytes())['observation']
  if obs['model_id']==mid and (d/'prediction.json').is_file() and (d/'prepared.png').is_file() and not obs.get('parent_plan_id'):
   v,k=closest(obs);hits.append((round(float(np.rad2deg(v)),4),k,d.name))
 except (KeyError,OSError,ValueError):pass
print('nearest',sorted(hits)[:10])

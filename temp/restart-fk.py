from tempfile import TemporaryDirectory
from pathlib import Path
import json,sys,numpy as np
r=Path('D:/s/repos/axol-controller')
sys.path[:0]=[str(r),str(r/'robot')]
from policy.cartesian_contract import absolute
from arm_model import Model
d=Path('D:/s/diagnostics/axol-cycles/8419421d-01fa-4374-b4e1-73b6caf8fc37')
p=json.loads((d/'prediction.json').read_bytes())['cartesian'];a=np.array(p['anchor'])
q=json.loads((d/'trajectory.json').read_bytes())['rows'][0]
with TemporaryDirectory() as tmp:
 path=Path(tmp)/'model.urdf';path.write_bytes(json.loads(json.loads((r/'tests/Axol.Motion.Tests/sdk-0237-motion-profile.json').read_bytes())['definition'])['urdf'].encode())
 m=Model(path)
 raw=absolute(a,p['actions'])[0]; pred=np.array([raw[:3],raw[10:13]])
 fk=np.array(m.tips(q[:7]+q[8:15])); print('target',pred,'FK',fk)
 frames=m.transforms(q[:7]+q[8:15]);print('gripper FK',np.array([frames[n][:3,3] for n in ('left_gripper','right_gripper')]))
 state=json.loads((d/'input.json').read_bytes())['observation']['state'];frames=m.transforms(state[:7]+state[8:15]);print('observed gripper',np.array([frames[n][:3,3] for n in ('left_gripper','right_gripper')]),'anchor',a[:3],a[10:13])
 d2=d.parent/'dc35cfcb-4cdd-47fc-aa59-3ed2f21fbe69'
 q2=json.loads((d2/'input.json').read_bytes())['observation']['state'];fs=m.transforms(q2[:7]+q2[8:15]);print('measured gripper link displacement mm',np.round(np.array([fs[n][:3,3]-frames[n][:3,3] for n in ('left_gripper','right_gripper')])*1000,1))

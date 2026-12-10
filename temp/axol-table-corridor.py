import sys,tempfile
from pathlib import Path
root=Path(r'D:/s/repos/axol-controller')
sys.path[:0]=[str(root/'robot'),str(root/'robot/tests')]
from arm_model import Model
import json
def sdk_fixture(folder):
 p=Path(folder)/"robot.urdf"
 p.write_bytes(json.loads(json.loads((root/"tests/Axol.Motion.Tests/sdk-0237-motion-profile.json").read_text())["definition"])["urdf"].encode())
 return Model(p),None
from preparation_geometry import default_pose_target,DEFAULT_DESTINATIONS,scene_default_pose_target
from preparation_kinematics import transforms,tips
from tip_height import _arm_surface_references
import numpy as np
with tempfile.TemporaryDirectory() as folder:
 m,_=sdk_fixture(folder)
 print(m.names, m.limits[:7])
 a=default_pose_target(DEFAULT_DESTINATIONS['vr_ready'],m.id)
 b=scene_default_pose_target(DEFAULT_DESTINATIONS['table_ready'],m,dict(operator_direct=True,pose_scene_override_policy="set_pose_scene_override_v3",table_ready_goal_height=.57))
 print(np.rad2deg(a[:7]),np.rad2deg(b[:7]))
 print([(str(x[0]),str(x[1])) for x in _arm_surface_references(m.id)][:14])
 for name,q in [('VR',a),('table',b)]:
  f=transforms(m,[q]);print(name,tips(f), f['left_w0'][0,:3,3])
 from itertools import product
 from preparation_geometry import Envelope
 env=Envelope(m)
 parts=_arm_surface_references(m.id)
 def evaluate(points,n=50):
  rows=np.vstack([np.linspace(s,t,n) for s,t in zip(points,points[1:])])
  f=transforms(m,rows)
  lows=[]; highs=[];wrist=[]
  for name,link,v in parts:
   frame=f[link]
   p=frame[:,:3,:3]@v.T+frame[:,:3,3,None]
   lo=p[:,2].min(axis=1); hi=p[:,0].max(axis=1)
   low=lo<=.605
   if low.any():
    lows.append(hi[low].max())
    if any(k in name for k in ['_w','finger','gripper']):wrist.append(hi[low].max())
   highs.append(np.abs(p[:,1]).max())
  return np.round([max(lows),max(wrist),max(highs)],4)
 print("direct",evaluate([a,b]))
 seq=[]
 for fs in product([0.,.5,1.],repeat=3):
  for elbow in [.5,.75,1.]:
   for wrist in [0.,1.]:
    fractions=np.tile([*fs,elbow,wrist,wrist,wrist],2)
    q=a+(b-a)*fractions
    vals=evaluate([a,q,b],17)
    seq.append((vals[0],vals[1],vals[2],list(fractions[:7])))
 print("best",sorted(seq)[:6])

 def ring(args,report=False):
  q=np.array(b)
  d=np.deg2rad(args)
  q[:7]+=d;q[7:]-=d
  if np.any((q<m.limits[:,0])|(q>m.limits[:,1])):return 10.
  f=transforms(m,np.array([q]))
  z=min((f[link][:,:3,:3]@v.T+f[link][:,:3,3,None])[:,2].min() for n,link,v in parts if any(k in n for k in ['w0','w1','w2','finger','gripper']))
  s=evaluate([a,q,b],42)
  return s[0]+max(.635-z,0)*4+2*max(0,s[2]-.62)+.000001*np.sum(np.abs(args)) if not report else (q,s,z)
 rng=np.random.default_rng(2)
 xs=rng.uniform([-35,-40,-65,-35,-30,-45,-20],[70,30,45,0,30,30,20],(1500,7))
 best=min(xs,key=ring)
 q,s,z=ring(best,True)
 print("staged delta, low reach, waypoint height",np.round(best),evaluate([a,q,b],501),z)
 print("q degrees",np.round(np.rad2deg(q[:7]),1))
 from preparation_kinematics import validate
 rows=np.vstack([np.linspace(a,q,501),np.linspace(q,b,501)])
 for edge in [.18,.20,.22,.24,.26,.28,.30,.32,.34,.36,.38,.40]:
  try:
   validate(m,env,rows,dict(forward=2,side=.8,rear=.9),table=dict(near=edge,far=1.5,left=1.,right=-1.,height=.57));print("first sampled feasible edge",edge);break
  except ValueError as e:
   print("edge",edge,str(e)[:100])
 import json
 pool=[best,np.round(best/5)*5,[-30,-20,-55,-8,-20,-40,15],[-30,-20,-50,0,0,0,0],[-30,-20,-50,-10,0,-35,0],[-25,-20,-35,0,0,-25,0]]+list(sorted(xs,key=ring)[:50])
 pool=[list(d) for d in pool if ring(d)<10.]
 (Path(__file__).parent/'corridor-candidates.json').write_text(json.dumps(dict(vr=a.tolist(),table=b.tolist(),candidates=pool)))
 from preparation_geometry import asset
 for profile in ['preparation_default_table','preparation_default_table_splayed']:
  levels=asset('training_ready_pose.json',m.id)['table_ready_full_arm_levels'][m.id][profile]
  for j,c in enumerate([b]+list(map(np.array,levels))):
   f=transforms(m,np.array([c]))
   lowx=[(name,(f[name][0,:3,:3]@v.T+f[name][0,:3,3,None])) for name,v in env.boxes]
   below=[(p[0].max(),name) for name,p in lowx if p[2].min()<=.605]
   print('endpoint',profile,j,max(below))
 poolfile=Path(__file__).parent/'corridor-candidates.json'
 item=json.loads(poolfile.read_text())
 chosen=[-26.,-23.,-44.,-3.,-23.,25.,11.]
 via=b+np.deg2rad(chosen+[-x for x in chosen])
 print('via left/right',via.tolist())
 for dest in ('table_ready','table_ready_splayed'):
  for g in [default_pose_target(DEFAULT_DESTINATIONS[dest],m.id),scene_default_pose_target(DEFAULT_DESTINATIONS[dest],m,dict(operator_direct=True,pose_scene_override_policy="set_pose_scene_override_v3",table_ready_goal_height=.57))]:
   print('route',dest,np.rad2deg(g[3]),evaluate([a,via,g],500))
 item['via']=via.tolist()
 item['goals']=[v.tolist() for d in ('table_ready','table_ready_splayed') for v in [default_pose_target(DEFAULT_DESTINATIONS[d],m.id),scene_default_pose_target(DEFAULT_DESTINATIONS[d],m,dict(operator_direct=True,pose_scene_override_policy="set_pose_scene_override_v3",table_ready_goal_height=.57))]]
 poolfile.write_text(json.dumps(item))
 mid=via.copy()
 def stats(points):
  rows=np.vstack([np.linspace(u,v,161) for u,v in zip(points,points[1:])])
  f=transforms(m,rows)
  wrist=[]; allparts=[]; rear=[];side=[];height=[]
  for name,v in env.boxes:
   if not name.startswith(('right_','left_')):continue
   t=f[name]
   p=t[:,:3,:3]@v.T+t[:,:3,3,None]
   lo=p[:,2].min(1);hi=p[:,0].max(1)
   if np.any(lo<=.605):allparts.extend(hi[lo<=.605])
   if any(k in name for k in ('_w','gripper')):
    if np.any(lo<=.605):wrist.extend(hi[lo<=.605])
    height.append(lo[-1])
   rear.append(p[:,0].min());side.append(abs(p[:,1]).max())
  return [round(float(v),4) for v in (max(wrist,default=-1),max(allparts,default=-1),min(rear),max(side),min(height))]
 print('box stats direct',stats([a,b]),'lift',stats([a,via]),'transfer',stats([via,b]))
 stages=[]
 for sh in [-65,-55,-45,-35,-25]:
  for rot in [-65,-40,-20,0,20]:
   out=a.copy()
   out[[1,8]]=np.deg2rad([sh,-sh]);out[[2,9]]=np.deg2rad([rot,-rot])
   s=stats([a,out,via])
   if s[3]<.96:stages.append((s[0],s,out))
 print('5 best low-x side routes',[(v,s) for v,s,o in sorted(stages,key=lambda p:p[0])[:5]])
 item['sideways']=[o.tolist() for v,s,o in sorted(stages,key=lambda p:p[0])]
 poolfile.write_text(json.dumps(item))
 high=[]
 out=a.copy();out[[1,8]]=np.deg2rad([-35,35]);out[[2,9]]=np.deg2rad([-65,65])
 for adj1,adj2,adj3 in product([0,-10,10],[-10,-20,-30],[0,-10,10]):
  h=via.copy()
  for i,deg in enumerate([adj1,adj2,adj3]):
   h[i]+=np.deg2rad(deg);h[i+7]-=np.deg2rad(deg)
  vals=stats([a,out,h])
  if vals[4]>.635 and vals[0]<.18:
   high.append((vals[3],vals,h))
 print('high',[(s,np.rad2deg(h[:3]).round(0)) for _,s,h in sorted(high,key=lambda p:p[0])[:8]])
 item['out']=out.tolist();item['high']=[h.tolist() for _,s,h in sorted(high,key=lambda p:p[0])]
 poolfile.write_text(json.dumps(item))

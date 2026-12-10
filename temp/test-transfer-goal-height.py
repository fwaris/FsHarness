import sys,json,tempfile
from pathlib import Path
from unittest.mock import patch
r=Path('D:/s/repos/axol-controller')
sys.path[:0]=[str(r/'robot'),str(r/'robot/tests')]
from arm_model import Model
def sdk_fixture(folder):
 bundle=json.loads((r/'tests/Axol.Motion.Tests/sdk-0237-motion-profile.json').read_text())
 path=Path(folder)/'arm.urdf';path.write_bytes(json.loads(bundle['definition'])['urdf'].encode())
 return Model(path),bundle
from jetson_pose import named_pose, transfer_points
from preparation_geometry import DEFAULT_DESTINATIONS,DEFAULT_POSE_POLICY,CARRY_POLICY,default_pose_target
import numpy as np
with tempfile.TemporaryDirectory() as folder:
 m,bundle=sdk_fixture(folder)
 vr=DEFAULT_DESTINATIONS['vr_ready']; start=default_pose_target(vr,m.id)
 for profile in (DEFAULT_DESTINATIONS['table_ready'],vr,DEFAULT_DESTINATIONS['table_ready_splayed'],vr):
  from preparation_geometry import scene_default_pose_target
  extra=dict(operator_direct=True,pose_scene_override_policy="set_pose_scene_override_v3")
  if profile!=vr: extra["table_ready_goal_height"]=.57
  goal=scene_default_pose_target(profile,m,extra)
  pts=transfer_points(m,start,goal,profile)
  assert len(pts)==4
  action=dict(kind=profile,model_id=m.id,request_id='preview',carry_policy=CARRY_POLICY,default_pose_policy=DEFAULT_POSE_POLICY,preparation_binding=dict(location='unmodeled_scene',carry_policy=CARRY_POLICY,default_pose_policy=DEFAULT_POSE_POLICY),**extra)
  with patch('app_motion_model.collision_context',return_value=(m,None,None,m.names)),patch('app_motion_model.model_bundle',return_value=bundle):
   plan=named_pose(dict(action=action,start=start.tolist()),True,dict(elbow=.015,velocity=.05,acceleration=.05,tip=.01))
  rows=np.array(plan['path'])
  for p in pts: assert np.min(np.max(np.abs(rows-p),axis=1))<1e-8
  print(profile,len(rows),plan['duration'],flush=True)
  start=goal




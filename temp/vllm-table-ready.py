import json,sys,subprocess,time,uuid
from pathlib import Path
import numpy as np
repo=Path('D:/s/repos/axol-controller');sys.path.insert(0,str(repo))
from policy.cartesian_contract import absolute
source=Path('D:/s/diagnostics/axol-cycles/1a228e8d-7dfb-420e-8182-837f3eac33ef')
out=Path('temp/vllm-table-ready');out.mkdir(exist_ok=True)
load=lambda p:json.loads(p.read_bytes())
def api(path,args=()):
 res=subprocess.run(['curl.exe','--noproxy','*','-fsS','--max-time','65',*args,'http://127.0.0.1:8010'+path],capture_output=True,check=True)
 return json.loads(res.stdout)
i=load(source/'input.json');p=load(source/'prediction.json');cp=p['cartesian']; live=api('/v1/axol/contract');model=live['model'];contract=live['contract']
assert contract['contract_id']==cp['contract_id'] and model.endswith('iter-1000')
print(model,flush=True)
extra=dict(axol_state=p['input_state'],domain_id=33,raw_action_dim=20,action_chunk_size=32,action_mode='policy',image_size=[192,320,192,307],action_start_frame_offset=0,use_system_prompt=False,use_resolution_template=False,use_duration_template=False,guardrails=False,num_inference_steps=16,guidance_scale=1.5,flow_shift=5.,seed=42,axol_contract_id=cp['contract_id'],axol_geometry_id=contract['geometry']['model_id'],axol_observation_id=cp['observation_id'],axol_capture_time_s=cp['capture_time_s'])
assert np.allclose(extra['axol_state'],cp['anchor'])
original=i['prompt'].replace('Actions: left seven absolute joints and gripper, then right seven joints and gripper.','Actions: left tool position, orientation and gripper, then right tool position, orientation and gripper; poses relative to each observed tool frame.')
instr=json.loads(original)['actions'][0]['description'].split('Axol dual-arm robot: ')[1].split(' View:')[0]
def infer(tag,prompt):
 fields=dict(model=model,prompt=prompt,extra_params=json.dumps(extra),num_frames='33',fps='15',size='320x192',num_inference_steps='16',guidance_scale='1.5',flow_shift='5',seed=str(extra['seed']))
 args=[v for k,b in fields.items() for v in ['--form-string',k+'='+b]]+['-F','input_reference=@'+str(source/'prepared.png')+';type=image/png']
 job=api('/v1/videos',args)
 for _ in range(1000):
  if job['status']=='completed':break
  if job['status'] not in ['queued','pending','running','in_progress']:raise Exception(job['status'])
  time.sleep(.2);job=api('/v1/videos/'+job['id'])
 assert job['model']==model and job['status']=='completed'
 a=job['action'];a=np.array(a['data'] if isinstance(a,dict) else a).reshape(32,20)
 (out/(tag+'.json')).write_text(json.dumps(dict(model=model,prompt=prompt,seed=extra['seed'],actions=a.tolist(),anchor=extra['axol_state'])))
 delta=(absolute(extra['axol_state'],a)-extra['axol_state'])[:,[0,1,2,10,11,12]]*1000
 print(tag,'first',delta[0].round(1),'last',delta[-1].round(1),'max excursion',np.linalg.norm(delta.reshape(-1,2,3),axis=-1).max(0).round(1),'jaw range',a[:,[9,19]].min(0),a[:,[9,19]].max(0),flush=True)
 return a
import csv,itertools,hashlib
from policy.cartesian_contract import unpack
tests={
 'original':instr,
 'cube':'Reach toward the pink cube with the right hand. Keep the left hand still.',
 'cylinder':'Reach toward the black cylinder with the right hand. Keep the left hand still.',
 'still':'Keep both hands still.',
 'right_up':'Lift the right gripper straight up by 5 cm. Keep the left hand still.',
 'left_up':'Lift the left gripper straight up by 5 cm. Keep the right hand still.',
 'right_forward':'Move the right gripper forward by 5 cm toward the front of the robot. Keep the left hand still.'}
spec=load(repo/'src/Axol.Client/Assets/training-ready-pose.json')
obs=i['observation'];state=np.delete(obs['state'],[7,15]);levels=spec['table_ready_full_arm_levels'][obs['model_id']]['preparation_default_table_splayed']
err=np.rad2deg(np.abs(state-np.array(levels[2]))); assert err.max()<1.1
summary=[]; paths={}
for seed in [42,43,44]:
 extra['seed']=seed
 for name in (list(tests)+['repeat'] if seed==42 else list(tests)[1:]):
  command=tests.get(name,instr);tag=f'{seed}-{name}';a=infer(tag,original.replace(instr,command))
  absrows=absolute(cp['anchor'],a);off=absrows-np.array(cp['anchor'])
  pos=off[:,[0,1,2,10,11,12]].reshape(32,2,3)*1000
  paths[seed,name]=pos
  poses=unpack(absrows)[0];anchor=unpack(cp['anchor'])[0]
  for j,side in enumerate(['left','right']):
   rot=np.rad2deg(np.arccos(np.clip(((poses[:,j,:3,:3]*anchor[j,:3,:3]).sum(axis=(1,2))-1)/2,-1,1)))
   jaw=a[:,[9,19][j]]
   summary.append(dict(seed=seed,prompt=name,side=side,first_dx=pos[0,j,0],first_dy=pos[0,j,1],first_dz=pos[0,j,2],last_dx=pos[-1,j,0],last_dy=pos[-1,j,1],last_dz=pos[-1,j,2],peak_distance_mm=np.linalg.norm(pos[:,j,:],axis=1).max(),peak_rotation_deg=rot.max(),min_jaw=jaw.min(),max_jaw=jaw.max()))
  with (out/'displacements.csv').open('w',newline='') as f:
   w=csv.DictWriter(f,fieldnames=list(summary[0]));w.writeheader();w.writerows(summary)
for seed in [42,43,44]:
 print('cube-cylinder right mean mm',seed,np.linalg.norm((paths[seed,'cube']-paths[seed,'cylinder'])[:,1,:],axis=1).mean())
print('exact original repeat',load(out/'42-original.json')['actions']==load(out/'42-repeat.json')['actions'])
print('posture maximum joint deviation degrees',err.max(),'rms',np.sqrt((err**2).mean()))
(out/'conditions.json').write_text(json.dumps(dict(endpoint='http://127.0.0.1:8010',engine='vLLM-Omni',model=model,source=str(source),image_sha256=hashlib.sha256((source/'prepared.png').read_bytes()).hexdigest(),table_ready_max_joint_error_deg=float(err.max()),prompts=tests,seeds=[42,43,44]),indent=2))

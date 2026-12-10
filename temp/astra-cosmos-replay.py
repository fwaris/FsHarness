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

base=out
out=Path("temp/astra-cosmos-table-ready"); out.mkdir(exist_ok=True)
rewrite="Keep the left hand still, open the right gripper, and bring it to a hover directly above the small pink cube."
scores=[]
for seed in [42,43,44]:
 extra["seed"]=seed
 for tag,phrase in [("original",instr),("astra",rewrite)]:
  a=infer(f"{seed}-{tag}",original.replace(instr,phrase))
  xyz=(absolute(cp["anchor"],a)-cp["anchor"])[:,[0,1,2,10,11,12]].reshape(32,2,3)*1000
  scores.append(dict(seed=seed,prompt=tag,left_peak_mm=float(np.linalg.norm(xyz[:,0,:],axis=1).max()),right_end_mm=xyz[-1,1,:].tolist(),right_end_jaw=float(a[-1,19]),right_min_jaw=float(a[:,19].min()),right_max_jaw=float(a[:,19].max()),right_open_fraction=float((a[:,19]>=.95).mean())))
  if tag=="original": reference=xyz; control=a
  else: scores[-1]["mean_right_change_mm"]=np.linalg.norm((xyz-reference)[:,1,:],axis=1).mean().item()
(out/"scores.json").write_text(json.dumps(scores,indent=2))
print(json.dumps(scores,indent=1))


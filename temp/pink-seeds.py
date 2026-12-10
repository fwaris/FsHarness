import importlib.util,numpy as np
s=importlib.util.spec_from_file_location('replay','temp/pink-study.py')
p=importlib.util.module_from_spec(s);s.loader.exec_module(p)
for seed in [43,44,45]:
 p.extra['seed']=seed; rr={}
 for tag,instruction in [('cube','Reach toward the pink cube with the right hand. Keep the left hand still.'),('cylinder','Reach toward the black cylinder with the right hand. Keep the left hand still.'),('still','Keep both hands still.')]:
  rr[tag]=p.infer(tag+str(seed),p.original.replace(p.instr,instruction))
 print('seed',seed,'mean RH cube vs cylinder mm',1000*np.linalg.norm((rr['cube']-rr['cylinder'])[:,10:13],axis=1).mean())

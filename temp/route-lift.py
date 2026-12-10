exec(open("temp/axol-table-corridor.py").read().split(" parts=_arm_surface")[0]+"""
 import json
 c=json.loads(Path('temp/corridor-candidates.json').read_text())
 out=np.array(c['out']); via=np.array(c['via'])
 for joint in (0,3,5):
  for angle in [-20,-10,5,10,20,35]:
   o=out.copy();o[joint]+=np.deg2rad(angle);o[joint+7]-=np.deg2rad(angle)
   f=transforms(m,np.linspace(a,o,201))
   vals=[]
   for n,v in env.boxes:
    if n.endswith('gripper'):
     p=f[n][:,:3,:3]@v.T+f[n][:,:3,3,None]
     z=p[:,2].min(1);vals.append(round(float((z.min()-z[0])*1000),2))
   print(joint,angle,vals)
""")

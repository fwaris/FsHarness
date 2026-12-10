exec(open('temp/track-restart.py').read().split("print('prompt'")[0])
sys.path.insert(0,'D:/s/repos/axol-controller')
from policy.cartesian_contract import absolute
raw=[]; acc=[]; picked=[]
for o,d,a,w,u,r,i in data:
 cp=read(d/'prediction.json').get('cartesian')
 if cp is None:continue
 anchor=np.asarray(cp['anchor']); pose=absolute(anchor,np.array(cp['actions']))-anchor
 first=pose[0,[0,1,2,10,11,12]]*1000
 raw.append(first)
 if u.get('uploaded'): acc.append(first)
 if read(d/'solved-ik.json').get('residuals_mm_deg'):picked.append(d.name)
print('raw n',len(raw),'initial x negative per arm',(np.array(raw)[:,[0,3]]<0).sum(0),'median first target mm',np.median(raw,axis=0).round(1))
if acc: print('uploaded n',len(acc),'initial x negative per arm',(np.array(acc)[:,[0,3]]<0).sum(0),'median',np.median(acc,axis=0).round(1))

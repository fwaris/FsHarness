import csv,numpy as np,json
from pathlib import Path
p=Path('temp/vllm-table-ready')
rows=list(csv.DictReader((p/'displacements.csv').open()))
def get(s,n,side):return next(r for r in rows if r['seed']==str(s) and r['prompt']==n and r['side']==side)
def xyz(r,when):return np.array([float(r[when+'_d'+j]) for j in 'xyz'])
for n in ('original','cube','cylinder','still','right_up','left_up','right_forward'):
 print(n,[(s,xyz(get(42,n,s),'first').round().tolist(),xyz(get(42,n,s),'last').round().tolist(),round(float(get(42,n,s)['peak_distance_mm']))) for s in ('left','right')])
for n,arm,axis in [('right_up','right',2),('left_up','left',2),('right_forward','right',0)]:
 other='right' if arm=='left' else 'left'
 for seed in [42,43,44]:
  v=xyz(get(seed,n,arm),'last');target=np.eye(3)[axis]*50
  print(n,seed,'axis',round(v[axis]),'endpoint error mm',round(np.linalg.norm(v-target)),'opposite arm peak',round(float(get(seed,n,other)['peak_distance_mm'])))
for seed in [42,43,44]:
 print('still',seed,[(s,round(float(get(seed,'still',s)['peak_distance_mm']))) for s in ('left','right')])

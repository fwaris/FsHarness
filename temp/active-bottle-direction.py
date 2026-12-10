from pathlib import Path
import json, numpy as np
d=Path('D:/s/diagnostics/axol-cycles/8419421d-01fa-4374-b4e1-73b6caf8fc37')
p=json.loads((d/'prediction.json').read_bytes())['cartesian']
for j,name in [(0,'left'),(10,'right')]:
 a=np.array(p['anchor'][j:j+10])
 u,v=a[3:6],a[6:9];R=np.column_stack([u,v,np.cross(u,v)])
 q=np.array(p['actions'][0][j:j+3]);delta=R@q
 print(name,'robot delta mm',np.round(delta*1000,1),'target',np.round(a[:3]+delta,4))
ik=json.loads((d/'solved-ik.json').read_bytes())
print('approach',ik['approach_fraction'],'first residual',str(ik['residuals_mm_deg'])[:320])


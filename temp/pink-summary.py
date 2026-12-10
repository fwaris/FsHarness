import numpy as np,json,csv,itertools
from pathlib import Path
p=Path('temp/cosmos-pink-study')
def xyz(tag):
 a=np.array(json.loads((p/(tag+'.json')).read_bytes())['actions'])
 return a[:,10:13]*1000
tags=['cube','cube43','cube44','cube45']
print('seed separation',np.round([np.linalg.norm(xyz(a)-xyz(b),axis=1).mean() for a,b in itertools.combinations(tags,2)],1))
scores=json.loads((p/'heldout-scores.json').read_bytes())['scores']
ref=Path('D:/s/models/axol-cartesian-experiment/evaluation/heldout-1000-v2')
cases=json.loads((ref/'cases.json').read_bytes())
with (p/'heldout-comparison.csv').open('w',newline='') as f:
 w=csv.DictWriter(f,fieldnames=['episode','frame','condition','position_mm','first_position_mm','last_position_mm','orientation_deg','jaw_mae']);w.writeheader()
 for s in scores:
  c=cases[s['case']];w.writerow(dict(episode=c['episode'],frame=c['frame'],condition=s['policy'],position_mm=s['pos_mm'],first_position_mm=s['first_mm'],last_position_mm=s['last_mm'],orientation_deg=s['orientation_deg'],jaw_mae=s['jaw_mae']))

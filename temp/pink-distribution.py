import json,collections,re,numpy as np
from pathlib import Path
m=json.loads(Path('D:/s/datasets/axol-cartesian-v1/manifest.json').read_bytes());train=[m['episodes'][str(i)]['tasks'][0].lower() for i in m['split']['train']]
for word in ['pink','cube','cylinder','right hand','right arm','left hand','stationary','keep both','\u0000']:
 print(word,sum(word in s for s in train))
print('examples', [s for s in train if 'pink' in s][:6])
base=Path('D:/s/models/axol-cartesian-experiment'); d=json.loads((base/'evaluation/heldout-1000-v2/cartesian-results.json').read_bytes())
print('archived',d['mean_metrics'],d['cases'][0].keys())
logs=[json.loads(x) for x in (base/'logs/cartesian-1000-metrics.jsonl').read_text().splitlines()]
print('loss',[(x['iteration'],round(x['action_loss'],3)) for x in logs if x.get('split')=='validation'][-16:])
p=Path('temp/cosmos-pink-study')
a,b=[np.array(json.loads((p/(n+'.json')).read_bytes())['actions']) for n in ['cube','cylinder']]
for j in (0,10):print('cube vs cylinder row avg mm',np.linalg.norm((a-b)[:,j:j+3],axis=-1).mean()*1000)

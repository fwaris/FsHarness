from collections import Counter
import json
from pathlib import Path
p=Path('C:/Users/Faisa/AppData/Local/Axol.Controller/diagnostics/desktop.jsonl')
e=[]
for line in p.read_text(encoding='utf-8-sig',errors='replace').splitlines():
 try:x=json.loads(line)['entry']
 except:continue
 if x['at']<'2026-12-10T17:35:10' or not ('task' in x['category'] or 'policy' in x['category']):continue
 e.append(x)
print(Counter((x['category'],x['event']) for x in e).most_common(35))
for x in [v for v in e if v['event'] not in ('stage','timing')][-10:]:
 print(x['at'],x['event'],str(x['fields'])[:700])

import json
from pathlib import Path
p=Path('C:/Users/Faisa/AppData/Local/Axol.Controller/diagnostics/desktop.jsonl')
for s in p.open(encoding='utf-8-sig'):
 x=json.loads(s)['entry']
 if x['at']<'2026-12-10T17:45:55' or x['category'] in ['camera','task.planning']:continue
 if x['category']=='arm.transport' and x['fields'].get('command')=='status':continue
 print(x['at'],x['category'],x['event'],str(x['fields'])[:380])

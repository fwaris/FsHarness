import csv,json,statistics
from pathlib import Path
p=Path(__file__).parent
def read(f):
    return [json.loads(line) for line in (p/f).read_text(encoding="utf-8-sig").splitlines()]
old={row['capture']:row for row in read('final.jsonl')}
reference={row['capture']:row for row in read('before.jsonl')}
trials=read('task-native.jsonl')
assert len(trials)==len(old)*3==21
out=[]
for key,baseline in old.items():
    rows=[r for r in trials if r['capture']==key]
    assert sorted(r['trial'] for r in rows)==[1,2,3]
    diffs=[]
    for r in rows:
        for expected in [baseline,reference[key]]:
            assert r['status']==expected['status'] and r['detail']==expected['detail']
            assert len(r['accepted_rows'])==len(expected['accepted_rows'])
            for a,b in zip(r['accepted_rows'],expected['accepted_rows']):
                assert len(a)==len(b)==16
                diffs.extend(abs(x-y) for x,y in zip(a,b))
    worst=max(diffs,default=0)
    assert worst<2e-11, (key,worst)
    out.append({'capture':key,'decision':baseline['detail'],'previous_recorded_planning_ms':round(baseline['planning_ms'],2),
                **{'median_'+name:round(statistics.median(r[name] for r in rows),2) for name in ('planning_ms','ik_and_retarget_ms','workstation_preflight_ms')},
                'trials':len(rows),'max_joint_or_jaw_difference':worst})
with (p/'task-native-comparison.csv').open('w',newline='') as f:
    writer=csv.DictWriter(f,fieldnames=out[0]);writer.writeheader();writer.writerows(out)
print('Recorded outcomes and accepted row values verified',len(trials))
for row in out: print(row['capture'][:8],row['previous_recorded_planning_ms'],row['median_planning_ms'],row['max_joint_or_jaw_difference'])

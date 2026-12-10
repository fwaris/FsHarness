from pathlib import Path
import shutil, xml.etree.ElementTree as ET, subprocess, os
repo=Path('D:/s/repos/axol-controller')
src=repo/'src/Axol.Motion'
here=Path(__file__).resolve().parent
out=here/'bin'
orig=repo/'benchmarks/Axol.Preflight.Replay/bin/Release/net11.0'
out.mkdir(exist_ok=True)
for p in orig.iterdir():
 if p.is_file(): shutil.copy2(p,out/p.name)
if (orig/'preflight').exists(): shutil.copytree(orig/'preflight',out/'preflight',dirs_exist_ok=True)
t=(src/'CartesianPlanner.fs').read_text()
t=t.replace('        let solve side chain seed (target: ToolAction) =','''        let counts = System.Collections.Generic.Dictionary<string, int * int64>()
        let mutable rowNumber = 0
        let mutable phase = "original"
        let timed kind f =
            let key = sprintf "%d/%s/%s" rowNumber phase kind
            let began = Stopwatch.GetTimestamp()
            try f ()
            finally
                let n,t = match counts.TryGetValue key with | true,v -> v | _ -> 0,0L
                counts[key] <- (n+1,t+Stopwatch.GetTimestamp()-began)

        let solve side chain seed (target: ToolAction) =''').replace('match NativeIk.solve options chain target.Pose seed with','match timed ("ik-" + side) (fun () -> NativeIk.solve options chain target.Pose seed) with',1)
t=t.replace('        let checkEdge seed row =','        let checkEdgeCore seed row =',1).replace('        let alternatives side','        let checkEdge seed row = timed "edge" (fun () -> checkEdgeCore seed row)\n\n        let alternatives side',1)
t=t.replace('            | Error initial ->','            | Error initial ->\n                phase <- "posture"\n                eprintfn "FIRST %d %s" rowNumber initial',1)
t=t.replace('                let candidates side offset','                phase <- "lift"\n                eprintfn "LIFT %d %s" rowNumber original\n                let candidates side offset',1)
t=t.replace('                match withClearance (index > 0)','                rowNumber <- index+1\n                phase <- "original"\n                match withClearance (index > 0)',1)
a=t.index('        match checkEdge state state with'); b=t.index('    let solveJointChunkWithin',a)
t=t[:a]+'        try\n'+''.join('    '+line if line.strip() else line for line in t[a:b].splitlines(True))+'''        finally
            for kv in counts do
                let n,t = kv.Value
                eprintfn "PROFILE %s %d %.3f" kv.Key n (float t * 1000. / float Stopwatch.Frequency)

'''+t[b:]
(here/'CartesianPlanner.fs').write_text(t)
files=[(here if x.attrib['Include']=='CartesianPlanner.fs' else src)/x.attrib['Include'] for x in ET.parse(src/'Axol.Motion.fsproj').iter('Compile')]
files.insert(0,src/'obj/Release/net11.0/Axol.Motion.AssemblyInfo.fs')
net=Path('C:/Program Files/dotnet')
refs=list(sorted((net/'packs/Microsoft.NETCore.App.Ref').glob('11.*/ref/net11.0'))[-1].glob('*.dll'))+[out/(n+'.dll') for n in ['FSharp.Core','MathNet.Numerics','FsIK','FsMotion','FSharp.Control.AsyncSeq']]
cmd=['dotnet',str(net/'sdk/11.0.100/FSharp/fsc.dll'),'--target:library','--targetprofile:netcore','--noframework','--optimize+','--out:'+str(out/'Axol.Motion.dll')]+['-r:'+str(r) for r in refs]+list(map(str,files))
subprocess.run(cmd,check=True)
for c in ['5ee9c243-3255-4629-9813-a95adcfe4e82','70792ae1-efe5-44c8-87a9-87a45b5df3ac']:
 with (here/(c+'.jsonl')).open('w') as stdout,(here/(c+'.log')).open('w') as stderr:
  subprocess.run([str(out/'Axol.Preflight.Replay.exe'),str(Path('D:/s/diagnostics/axol-cycles')/c)],env=dict(os.environ,AXOL_REPLAY_TRIALS='1'),stdout=stdout,stderr=stderr,check=True)


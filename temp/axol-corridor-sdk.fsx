#I @"D:/s/repos/axol-controller/benchmarks/Axol.Preflight.Replay/bin/Release/net11.0"
#r "FsIK.dll"
#r "FsMotion.dll"
#r "Axol.Motion.dll"
open System
open System.IO
open System.Reflection
open System.Text.Json
open System.Runtime.InteropServices
open Axol.Motion
let root = @"D:/s/repos/axol-controller/benchmarks/Axol.Preflight.Replay/bin/Release/net11.0"
let asm = typeof<MotionModel>.Assembly
let lib = NativeLibrary.Load(Path.Combine(root,"axol_camera.dll"))
NativeLibrary.SetDllImportResolver(asm, fun name _ _ -> if name="axol_camera" then lib else 0n)
use profile = JsonDocument.Parse(File.ReadAllBytes(@"D:/s/diagnostics/axol-cycles/5ee9c243-3255-4629-9813-a95adcfe4e82/planning-profile.json"))
let sdk = MotionModel.loadWithIk true @"C:/s/repos/fsharness/temp/axol-native-parity/debug" profile.RootElement

let data=JsonDocument.Parse(File.ReadAllText(Path.Combine(__SOURCE_DIRECTORY__,"corridor-candidates.json")))
let row (v:JsonElement)=v.EnumerateArray() |> Seq.map _.GetDouble() |> Seq.toList
let a=row(data.RootElement.GetProperty "vr")
let b=row(data.RootElement.GetProperty "table")
let table={Near=0.32;Far=1.5;Right= -1.;Left=1.;Height=0.57}
let edge a b =
 let cfg q=List.zip sdk.NativeJoints q |> Map.ofList
 match sdk.Collision.Edge (cfg a) (cfg b) Threading.CancellationToken.None with
 | Ok FsMotion.ClearEdge -> ()
 | result -> failwithf "%A" result
let check points =
 try
  for a,b in List.pairwise points do
   edge a b
   for i in 0..100 do
    let q=List.map2(fun a b -> a+float i/100.*(b-a)) a b
    MotionGeometry.check sdk q None None (Some table) |>ignore
  "clear"
 with e -> e.Message
printfn "direct %s" (check [a;b])
for d in data.RootElement.GetProperty("candidates").EnumerateArray() |> Seq.map row |> Seq.truncate 30 do
 let mid=List.map2 (+) b ((d @ List.map (~-) d) |> List.map(fun x->x*Math.PI/180.))
 printfn "%A => %s" (d |> List.map round) (check [a;mid;b])
let via=row(data.RootElement.GetProperty "via")
let gs=data.RootElement.GetProperty("goals").EnumerateArray() |>Seq.map row
for g in gs do
 printfn "via to goal %s" (check [a;via;g])
 printfn "reverse %s" (check [g;via;a])
for o in data.RootElement.GetProperty("sideways").EnumerateArray() |> Seq.map row do
 if check [a;o;via;b]="clear" then printfn "clear via outer %A" (o[..3] |> List.map (fun x->round(x*180./Math.PI)))
let out=row(data.RootElement.GetProperty "out")
for i,h in data.RootElement.GetProperty("high").EnumerateArray() |> Seq.map row |> Seq.indexed do
 let tests=gs |>Seq.collect(fun g->[check [a;out;h;g];check [g;h;out;a]]) |> Seq.toList
 printfn "high %d %b %s" i (tests |> List.forall ((=)"clear")) tests.Head
for g in gs do
 printfn "selected forward %s return %s" (check [a;out;via;g]) (check [g;via;out;a])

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
let calibration=JsonDocument.Parse(File.ReadAllText(@"D:/s/repos/axol-controller/src/Axol.Client/Assets/training-ready-pose.json"))
let spec=calibration.RootElement.GetProperty("vr_table_routes").GetProperty(sdk.Id)
let via=spec.GetProperty("waypoints").EnumerateArray() |> Seq.map row |> Seq.toList
for g in spec.GetProperty("table_endpoints").EnumerateArray() |> Seq.map row do
 let points=[a] @ via @ [g]
 for path in [points; List.rev points] do
  let result=check path
  printfn "SDK route: %s" result
  if result<>"clear" then failwith result

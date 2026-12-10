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
let model = {sdk with MinimumTipHeight=Some 0.57}
let flags=BindingFlags.Static ||| BindingFlags.Public ||| BindingFlags.NonPublic
let methodInfo=asm.GetType("Axol.Motion.MotionGeometry").GetMethod("withTaskScene",flags).MakeGenericMethod(typeof<bool>)
let check m = methodInfo.Invoke(null,[|box (Some m); box FsIK.Solver.defaults; box (fun (pointer:nativeint) -> pointer<>0n)|]) :?> bool
printfn "recorded SDK scene uses Rust directly: %b" (check model)
let custom = {model with Collision={model.Collision with Edge=fun _ _ _ -> Error "custom"}}
printfn "substituted checker uses callback: %b" (not(check custom))
if not (check model) || check custom then failwith "Unexpected task geometry routing"

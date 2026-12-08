use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::path::Path;

pub type Row = [f64; 20];
type Vec3 = [f64; 3];
// Orthonormal axes stored as columns, following axol_cartesian_tools_v1.
type Rotation = [Vec3; 3];
fn dot(a: Vec3, b: Vec3) -> f64 {
    (0..3).map(|i| a[i] * b[i]).sum()
}
fn unit(a: Vec3) -> Result<Vec3> {
    let length = dot(a, a).sqrt();
    ensure!(length >= 1e-8, "degenerate tool rotation");
    Ok(a.map(|x| x / length))
}
fn rotation(hand: &[f64]) -> Result<Rotation> {
    let x = unit(hand[3..6].try_into()?)?;
    let y: Vec3 = hand[6..9].try_into()?;
    let projection = dot(x, y);
    let y = unit(std::array::from_fn(|i| y[i] - projection * x[i]))?;
    Ok([
        x,
        y,
        [
            x[1] * y[2] - x[2] * y[1],
            x[2] * y[0] - x[0] * y[2],
            x[0] * y[1] - x[1] * y[0],
        ],
    ])
}
pub fn relative(anchor: &Row, target: &Row) -> Result<Row> {
    let mut out = *target;
    for side in [0, 10] {
        let base = rotation(&anchor[side..])?;
        let goal = rotation(&target[side..])?;
        let delta = std::array::from_fn(|i| target[side + i] - anchor[side + i]);
        for axis in 0..3 {
            out[side + axis] = dot(base[axis], delta);
            for col in 0..2 {
                out[side + 3 + 3 * col + axis] = dot(base[axis], goal[col]);
            }
        }
    }
    Ok(out)
}
pub fn percentile(xs: &[f64], q: f64) -> f64 {
    let mut v = xs.to_vec();
    v.sort_by(f64::total_cmp);
    let i = (v.len() - 1) as f64 * q;
    v[i.floor() as usize] + i.fract() * (v[i.ceil() as usize] - v[i.floor() as usize])
}
fn tool_error(actual: &[f64], target: &[f64]) -> Result<(f64, f64, bool)> {
    let delta = std::array::from_fn(|i| actual[i] - target[i]);
    let a = rotation(actual)?;
    let b = rotation(target)?;
    let trace: f64 = (0..3).map(|i| dot(a[i], b[i])).sum();
    Ok((
        dot(delta, delta).sqrt() * 1000.,
        ((trace - 1.) / 2.).clamp(-1., 1.).acos().to_degrees(),
        (actual[9] >= 0.5) == (target[9] >= 0.5),
    ))
}
pub fn compare(reference: &Path, candidate: &Path) -> Result<Value> {
    let a = super::reference(reference)?;
    let b = super::reference(candidate)?;
    let (mut distances, mut angles, mut agreed) = (Vec::new(), Vec::new(), 0);
    for (id, known) in a {
        let predicted = b.get(&id).context("unmatched observation")?;
        ensure!(
            known["model"].as_str().is_some()
                && known["model"] == predicted["model"]
                && known["contract_id"].as_str().is_some()
                && known["contract_id"] == predicted["contract_id"],
            "checkpoint mismatch for {id}"
        );
        let expected: Vec<Row> = serde_json::from_value(known["actions"].clone())?;
        let actual: Vec<Row> = serde_json::from_value(predicted["actions"].clone())?;
        ensure!(
            expected.len() == 32 && actual.len() == 32,
            "incomplete trajectory for {id}"
        );
        for (x, y) in actual.iter().zip(expected) {
            for side in [0, 10] {
                let (distance, angle, same) = tool_error(&x[side..], &y[side..])?;
                distances.push(distance);
                angles.push(angle);
                agreed += usize::from(same);
            }
        }
    }
    let position = percentile(&distances, 0.95);
    let orientation = percentile(&angles, 0.95);
    let gripper = agreed as f64 / distances.len() as f64;
    Ok(
        json!({"position_p95_mm":position,"orientation_p95_degrees":orientation,"gripper_agreement":gripper,"within_tolerances":position<=2. && orientation<=1. && gripper>=0.99}),
    )
}
pub fn metrics(anchor: &Row, actions: &[Row], targets: &[Row]) -> Result<Value> {
    ensure!(actions.len() == 32 && targets.len() == 32);
    let (mut pos, mut angle, mut jaw, mut agree) = (Vec::new(), 0., 0., 0);
    for (action, target) in actions.iter().zip(targets) {
        let target = relative(anchor, target)?;
        for s in [0, 10] {
            let (distance, degrees, same) = tool_error(&action[s..], &target[s..])?;
            pos.push(distance);
            angle += degrees;
            jaw += (action[s + 9] - target[s + 9]).abs();
            agree += usize::from(same);
        }
    }
    Ok(
        json!({"position_mae_mm":pos.iter().sum::<f64>()/64.,"position_p95_mm":percentile(&pos,0.95),
    "orientation_mae_deg":angle/64.,"jaw_mae":jaw/64.,"jaw_decision_agreement":agree as f64/64.}),
    )
}

//! Vector similarity helpers guarded for degenerate inputs.

/// Cosine similarity clamped to `[-1.0, 1.0]`.
///
/// Empty, length-mismatched, zero-norm, subnormal (norm at or below `f32::MIN_POSITIVE`) and
/// non-finite inputs answer a finite `0.0`; a finite result is always returned.
pub fn cosine(left: &[f32], right: &[f32]) -> f64 {
    if left.is_empty() || left.len() != right.len() {
        return 0.0;
    }
    let mut dot = 0.0f64;
    let mut left_norm = 0.0f64;
    let mut right_norm = 0.0f64;
    for (left, right) in left.iter().zip(right) {
        let left = f64::from(*left);
        let right = f64::from(*right);
        if !left.is_finite() || !right.is_finite() {
            return 0.0;
        }
        dot += left * right;
        left_norm += left * left;
        right_norm += right * right;
    }
    if !dot.is_finite() || !left_norm.is_finite() || !right_norm.is_finite() {
        return 0.0;
    }
    let left_norm = left_norm.sqrt();
    let right_norm = right_norm.sqrt();
    let floor = f64::from(f32::MIN_POSITIVE);
    if !left_norm.is_finite()
        || !right_norm.is_finite()
        || left_norm <= floor
        || right_norm <= floor
    {
        return 0.0;
    }
    let value = (dot / (left_norm * right_norm)).clamp(-1.0, 1.0);
    if value.is_finite() {
        value
    } else {
        0.0
    }
}

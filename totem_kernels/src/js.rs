//! JavaScript number semantics the plate code relies on.

/// Math.round
#[inline(always)]
pub fn round(v: f64) -> f64 {
    (v + 0.5).floor()
}

/// Math.hypot as V8 computes it: scaled, with a compensated sum.
#[inline]
pub fn hypot(x: f64, y: f64) -> f64 {
    let (x, y) = (x.abs(), y.abs());
    let max = x.max(y);
    if max == 0.0 {
        return 0.0;
    }
    let (mut sum, mut comp) = (0.0, 0.0);
    for v in [x, y] {
        let n = v / max;
        let term = n * n - comp;
        let next = sum + term;
        comp = (next - sum) - term;
        sum = next;
    }
    sum.sqrt() * max
}

/// Format `Math.round(v * 10) / 10` matching JavaScript number stringification.
pub fn push_f1(out: &mut String, v: f64) {
    if !v.is_finite() {
        out.push('0');
        return;
    }
    let n = round(v * 10.0) as i64;
    if n == 0 {
        out.push('0');
        return;
    }
    if n < 0 {
        out.push('-');
    }
    let a = n.unsigned_abs();
    out.push_str(&(a / 10).to_string());
    let frac = a % 10;
    if frac > 0 {
        out.push('.');
        out.push((b'0' + frac as u8) as char);
    }
}

pub fn fmt_f1(v: f64) -> String {
    let mut s = String::new();
    push_f1(&mut s, v);
    s
}

/// Format `Math.round(v * 100) / 100` matching JavaScript number stringification.
pub fn push_f2(out: &mut String, v: f64) {
    if !v.is_finite() {
        out.push('0');
        return;
    }
    let n = round(v * 100.0) as i64;
    if n == 0 {
        out.push('0');
        return;
    }
    if n < 0 {
        out.push('-');
    }
    let a = n.unsigned_abs();
    out.push_str(&(a / 100).to_string());
    let frac = a % 100;
    if frac > 0 {
        out.push('.');
        let d1 = (frac / 10) as u8;
        let d2 = (frac % 10) as u8;
        out.push((b'0' + d1) as char);
        if d2 > 0 {
            out.push((b'0' + d2) as char);
        }
    }
}

pub fn fmt_f2(v: f64) -> String {
    let mut s = String::new();
    push_f2(&mut s, v);
    s
}

//! Poster footer & signature (`src/core/footer.js` + `plate.js:signature`).

use crate::js::fmt_f1;

pub fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

pub fn build_poster_footer(w: f64, h: f64, footer_h: f64, title: &str, subtitle: &str, primary: &str) -> String {
    let font = "'Cinzel','Didot','Bodoni MT','Playfair Display','Georgia','Times New Roman',serif";
    let title_upper = title.to_uppercase();
    let sub_upper = subtitle.to_uppercase();
    let base_title_fs = (w * 0.036).max(18.0);
    let title_len = title_upper.encode_utf16().count() as f64;
    let title_fs = if title_len > 14.0 { base_title_fs * (14.0 / title_len) } else { base_title_fs };
    let sub_fs = (title_fs * 0.42).max(10.0);
    let cx = w * 0.5;
    let mut parts = Vec::new();

    if !title.is_empty() && !subtitle.is_empty() {
        let title_y = h - footer_h * 0.62;
        let div_y = h - footer_h * 0.43;
        let sub_y = h - footer_h * 0.22;
        let div_half = (w * 0.24).min((w * 0.1).max(title_len * title_fs * 0.44));
        parts.push(format!(
            "<text x=\"{}\" y=\"{}\" text-anchor=\"middle\" fill=\"{}\" font-family=\"{}\" font-size=\"{}\" font-weight=\"600\" letter-spacing=\"0.34em\">{}</text>",
            fmt_f1(cx), fmt_f1(title_y), primary, font, fmt_f1(title_fs), xml_escape(&title_upper)
        ));
        parts.push(format!(
            "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{}\" stroke-width=\"1\" stroke-opacity=\"0.65\"/>",
            fmt_f1(cx - div_half), fmt_f1(div_y), fmt_f1(cx - 8.0), fmt_f1(div_y), primary
        ));
        parts.push(format!(
            "<circle cx=\"{}\" cy=\"{}\" r=\"2.2\" fill=\"{}\" fill-opacity=\"0.75\"/>",
            fmt_f1(cx), fmt_f1(div_y), primary
        ));
        parts.push(format!(
            "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{}\" stroke-width=\"1\" stroke-opacity=\"0.65\"/>",
            fmt_f1(cx + 8.0), fmt_f1(div_y), fmt_f1(cx + div_half), fmt_f1(div_y), primary
        ));
        parts.push(format!(
            "<text x=\"{}\" y=\"{}\" text-anchor=\"middle\" fill=\"{}\" fill-opacity=\"0.82\" font-family=\"{}\" font-size=\"{}\" font-weight=\"500\" letter-spacing=\"0.32em\">{}</text>",
            fmt_f1(cx), fmt_f1(sub_y), primary, font, fmt_f1(sub_fs), xml_escape(&sub_upper)
        ));
    } else if !title.is_empty() {
        let title_y = h - footer_h * 0.42;
        parts.push(format!(
            "<text x=\"{}\" y=\"{}\" text-anchor=\"middle\" fill=\"{}\" font-family=\"{}\" font-size=\"{}\" font-weight=\"600\" letter-spacing=\"0.34em\">{}</text>",
            fmt_f1(cx), fmt_f1(title_y), primary, font, fmt_f1(title_fs), xml_escape(&title_upper)
        ));
    } else if !subtitle.is_empty() {
        let sub_y = h - footer_h * 0.42;
        parts.push(format!(
            "<text x=\"{}\" y=\"{}\" text-anchor=\"middle\" fill=\"{}\" fill-opacity=\"0.82\" font-family=\"{}\" font-size=\"{}\" font-weight=\"500\" letter-spacing=\"0.32em\">{}</text>",
            fmt_f1(cx), fmt_f1(sub_y), primary, font, fmt_f1((base_title_fs * 0.48).max(11.0)), xml_escape(&sub_upper)
        ));
    }

    format!("<g id=\"poster-footer\">{}</g>", parts.join(""))
}

pub fn build_signature(w: f64, h: f64, text: &str, dark: &str) -> String {
    let fs = w * 0.042;
    let y = h * 0.945;
    let right = w * 0.93;
    let lower = text.to_lowercase();
    let name = xml_escape(&lower);
    let name_len = lower.encode_utf16().count() as f64;
    let ring_x = right - fs * 0.4 - (fs * 1.5).max(name_len * fs * 0.64) - fs * 0.55;
    format!(
        "<g id=\"poster-footer\"><circle cx=\"{}\" cy=\"{}\" r=\"{}\" fill=\"none\" stroke=\"{}\" stroke-width=\"{}\"/><circle cx=\"{}\" cy=\"{}\" r=\"{}\" fill=\"#d8383f\"/><text x=\"{}\" y=\"{}\" text-anchor=\"end\" fill=\"{}\" font-family=\"'Segoe Script','Brush Script MT','Snell Roundhand',cursive\" font-size=\"{}\">{}</text></g>",
        fmt_f1(ring_x), fmt_f1(y - fs * 0.3), fmt_f1(fs * 0.21), dark, fmt_f1(fs * 0.075),
        fmt_f1(right), fmt_f1(y - fs * 0.24), fmt_f1(fs * 0.13),
        fmt_f1(right - fs * 0.4), fmt_f1(y), dark, fmt_f1(fs), name
    )
}

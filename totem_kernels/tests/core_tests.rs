use totem_kernels::{
    contour::{field_to_path, FieldPathOpts},
    font::layout_bodoni_default,
    js::hypot,
    plate::{generate, GenerateOptions, PlateOptions, Style},
    sample::{Image, Source},
};

fn fake_photo(w: usize, h: usize) -> (usize, usize, Vec<u8>) {
    let mut data = vec![0u8; w * h * 4];
    let soft = |d: f64| 1.0 / (1.0 + (-d).exp());
    for y in 0..h {
        for x in 0..w {
            let n = (((x * 7919 + y * 104729) % 7) as f64) - 3.0;
            let mut c = [70.0 + x as f64 * 0.25 + n, 60.0 + y as f64 * 0.12 + n, 58.0 + n];
            let blend = |c: &mut [f64; 3], to: [f64; 3], k: f64| {
                for j in 0..3 {
                    c[j] += (to[j] - c[j]) * k;
                }
            };
            blend(&mut c, [34.0, 26.0, 24.0], soft((190.0 - hypot(x as f64 - 210.0, (y as f64 - 230.0) * 0.8)) / 6.0));
            let lit = 1.0 - 0.25 * soft((x as f64 - 260.0) / 30.0);
            blend(&mut c, [224.0 * lit, 172.0 * lit, 148.0 * lit], soft((120.0 - hypot(x as f64 - 210.0, (y as f64 - 280.0) * 0.75)) / 5.0));
            for ex in [165.0, 255.0] {
                blend(&mut c, [40.0, 28.0, 26.0], soft((13.0 - hypot(x as f64 - ex, (y as f64 - 250.0) * 1.6)) / 2.0));
            }
            blend(&mut c, [150.0, 60.0, 60.0], soft((26.0 - hypot(x as f64 - 210.0, (y as f64 - 370.0) * 3.5)) / 2.0));
            let i = (y * w + x) * 4;
            data[i] = c[0].clamp(0.0, 255.0) as u8;
            data[i + 1] = c[1].clamp(0.0, 255.0) as u8;
            data[i + 2] = c[2].clamp(0.0, 255.0) as u8;
            data[i + 3] = 255;
        }
    }
    (w, h, data)
}

fn paint(w: usize, h: usize, f: impl Fn(usize, usize) -> [u8; 4]) -> (usize, usize, Vec<u8>) {
    let mut data = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let p = f(x, y);
            let i = (y * w + x) * 4;
            data[i..i + 4].copy_from_slice(&p);
        }
    }
    (w, h, data)
}

fn parse_nums(s: &str) -> Vec<f64> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'-' || b.is_ascii_digit() || b == b'.' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            if let Ok(v) = s[start..i].parse::<f64>() {
                out.push(v);
            }
        } else {
            i += 1;
        }
    }
    out
}

#[test]
fn field_to_path_square_disc_and_teardrop() {
    let n = 80usize;
    let make = |f: &dyn Fn(usize, usize) -> f32| -> Vec<f32> {
        (0..n * n).map(|i| f(i % n, i / n)).collect()
    };
    let sq = field_to_path(
        n,
        n,
        &make(&|x, y| if (20..60).contains(&x) && (20..60).contains(&y) { 1.0 } else { 0.0 }),
        |x, y| [x, y],
        &FieldPathOpts { eps: 0.8, ..Default::default() },
    );
    let sq_nums = parse_nums(&sq);
    assert!(!sq_nums.is_empty());
    for pair in sq_nums.chunks_exact(2) {
        let (x, y) = (pair[0], pair[1]);
        assert!(x.min(y) > 18.5 && x.max(y) < 60.5, "square bulged to {x},{y}");
    }

    let disc = field_to_path(
        n,
        n,
        &make(&|x, y| (25.5 - hypot(x as f64 - 40.0, y as f64 - 40.0)).clamp(0.0, 1.0) as f32),
        |x, y| [x, y],
        &FieldPathOpts { eps: 0.4, ..Default::default() },
    );
    assert!(!disc.contains('L'), "a disc has no straight runs: {disc}");
    let nums = parse_nums(&disc);
    let mut cur = [nums[0], nums[1]];
    let mut i = 2;
    while i + 5 < nums.len() {
        let c = [cur, [nums[i], nums[i + 1]], [nums[i + 2], nums[i + 3]], [nums[i + 4], nums[i + 5]]];
        let mid = [0, 1].map(|k| (c[0][k] + 3.0 * c[1][k] + 3.0 * c[2][k] + c[3][k]) / 8.0);
        assert!((hypot(mid[0] - 40.0, mid[1] - 40.0) - 25.0).abs() < 0.9, "disc radius off at {mid:?}");
        cur = c[3];
        i += 6;
    }

    let tear = make(&|x, y| {
        let (dx, dy) = (x as f64 - 12.0, y as f64 - 40.0);
        if hypot(dx - 38.0, dy) < 16.0 || (dx > 0.0 && dx < 31.0 && dy.abs() < dx * 0.46) { 1.0 } else { 0.0 }
    });
    let td = field_to_path(n, n, &tear, |x, y| [x, y], &FieldPathOpts { eps: 0.8, ..Default::default() });
    assert!(td.contains('C'), "collapsed to a point");
    let xs: Vec<f64> = parse_nums(&td).into_iter().step_by(2).collect();
    let max_x = xs.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let min_x = xs.iter().copied().fold(f64::INFINITY, f64::min);
    assert!(max_x > 60.0 && min_x < 18.0, "teardrop collapsed: {td}");
}

#[test]
fn baked_bodoni_covers_chars_and_ink_bounds() {
    for ch in "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789&".chars() {
        let s = ch.to_string();
        let layout = layout_bodoni_default(&s);
        assert!(!layout.polys.is_empty(), "empty polys for {ch}");
        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        for poly in &layout.polys {
            for &[x, y] in poly {
                assert!(x.is_finite() && y.is_finite(), "non-finite for {ch}");
                min_x = min_x.min(x);
                max_x = max_x.max(x);
            }
        }
        assert!(min_x.abs() < 1e-9, "{ch} min_x={min_x}");
        assert!((max_x - layout.width).abs() < 1e-9, "{ch} max_x={max_x} width={}", layout.width);
    }
    assert!(layout_bodoni_default("DIO").width > layout_bodoni_default("DI").width);
}

#[test]
fn classify_photo_and_flat() {
    let (w, h, data) = fake_photo(420, 560);
    assert_eq!(Image { w, h, data: (&data).into() }.classify(), Source::Photo);

    let (fw, fh, fdata) = paint(200, 300, |x, y| {
        if ((x >> 4) + (y >> 4)) % 2 != 0 { [30, 40, 60, 255] } else { [250, 250, 250, 255] }
    });
    assert_eq!(Image { w: fw, h: fh, data: (&fdata).into() }.classify(), Source::Flat);
}

#[test]
fn photo_shards_and_words_keep_face_clear() {
    let (w, h, data) = fake_photo(420, 560);
    let img = Image { w, h, data: (&data).into() };
    for style in [Style::Words, Style::Shards] {
        let mut opts = GenerateOptions {
            style,
            plate: PlateOptions {
                width: 1080,
                height: 1920,
                plate_grid: 700,
                typo_text: "ABBA".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        opts.plate.style = style;
        let res = generate(&img, &opts, None);
        assert!(res.svg.len() > 4000, "{style:?}: {} bytes", res.svg.len());
        assert!(!res.svg.contains("NaN") && !res.svg.contains("undefined") && !res.svg.contains("Infinity"));
    }

    let opts = GenerateOptions {
        style: Style::Words,
        plate: PlateOptions {
            style: Style::Words,
            width: 1080,
            height: 1920,
            plate_grid: 700,
            typo_text: "ABBA".into(),
            ..Default::default()
        },
        ..Default::default()
    };
    let res = generate(&img, &opts, None);
    let word_count = res.svg.matches("class=\"word\"").count();
    assert!(word_count >= 3, "a photo must get words too (got {word_count})");

    let s = 1080.0 / 420.0;
    let mut rest = res.svg.as_str();
    while let Some(pos) = rest.find("class=\"word\"") {
        rest = &rest[pos..];
        let d_start = rest.find(" d=\"").unwrap() + 4;
        let d_end = rest[d_start..].find('"').unwrap();
        let d = &rest[d_start..d_start + d_end];
        let nums = parse_nums(d);
        for pair in nums.chunks_exact(2) {
            let (px, py) = (pair[0] / s, pair[1] / s);
            assert!(hypot(px - 210.0, (py - 280.0) * 0.75) > 95.0, "word intruded face at {px},{py}");
        }
        rest = &rest[d_start + d_end..];
    }
}

#[test]
fn words_cjk_uses_textpath_and_escapes_xml() {
    let (w, h, data) = paint(420, 620, |x, y| {
        if x > 70 && x < 350 && y > 60 && y < 560 {
            if y < 220 { [45, 50, 80, 255] } else if x < 210 { [90, 120, 175, 255] } else { [200, 195, 185, 255] }
        } else {
            [255, 255, 255, 255]
        }
    });
    let img = Image { w, h, data: (&data).into() };
    let opts = GenerateOptions {
        style: Style::Words,
        plate: PlateOptions {
            style: Style::Words,
            width: 1080,
            height: 1920,
            plate_grid: 700,
            typo_text: "季雨&".into(),
            ..Default::default()
        },
        ..Default::default()
    };
    let res = generate(&img, &opts, None);
    assert!(res.svg.contains("<textPath "), "missing <textPath> in CJK words");
    assert!(res.svg.contains("季雨&amp;"), "missing escaped CJK text");
}

#[test]
fn original_style_exact_palette_hairline_alpha_and_odd_sizes() {
    let orig = |w: usize, h: usize, data: &[u8], inks: Option<usize>| {
        generate(
            &Image { w, h, data: data.into() },
            &GenerateOptions { style: Style::Original, inks, ..Default::default() },
            None,
        )
    };

    let (w, h, data) = paint(120, 200, |x, y| {
        if x > 30 && x < 90 && y > 40 && y < 100 { [32, 40, 64, 255] }
        else if y > 120 { [96, 192, 160, 255] }
        else { [240, 240, 224, 255] }
    });
    let r1 = orig(w, h, &data, None);
    let mut pal = r1.palette.clone();
    pal.sort();
    assert_eq!(pal, vec!["#202840", "#60c0a0", "#f0f0e0"]);
    assert!(r1.svg.contains("d=\"m0 0l240 0 0 "), "border missing: {}", &r1.svg[..r1.svg.len().min(300)]);
    assert!(r1.svg.contains("width=\"120\" height=\"200\""));
    assert!(!r1.svg.contains("NaN") && !r1.svg.contains("undefined"));

    let (w2, h2, data2) = paint(300, 400, |x, y| {
        if hypot(x as f64 - 270.0, y as f64 - 370.0) < 5.0 { return [224, 32, 48, 255]; }
        if y == 300 && x > 40 && x < 240 { return [64, 48, 64, 255]; }
        let k = (81.0 - hypot(x as f64 - 120.0, y as f64 - 150.0)).clamp(0.0, 2.0) / 2.0;
        let ch = |v: f64| (255.0 + (v - 255.0) * k).round() as u8;
        [ch(64.0), ch(48.0), ch(64.0), 255]
    });
    let r2 = orig(w2, h2, &data2, None);
    assert!(r2.palette.iter().any(|c| c.starts_with("#e")));
    assert!(r2.palette.iter().any(|c| c == "#ffffff"));

    let (w3, h3, data3) = paint(100, 100, |x, _| if x < 50 { [200, 0, 0, 255] } else { [0, 0, 0, 0] });
    let r3 = orig(w3, h3, &data3, None);
    assert_eq!(r3.palette, vec!["#c80000"]);

    for (ow, oh) in [(1usize, 1usize), (3, 200), (200, 2)] {
        let (_, _, od) = paint(ow, oh, |x, y| [(x % 256) as u8, (y % 256) as u8, 90, 255]);
        let ro = orig(ow, oh, &od, None);
        assert!(ro.svg.starts_with("<svg") && ro.svg.trim_end().ends_with("</svg>"), "{ow}x{oh}");
    }
}

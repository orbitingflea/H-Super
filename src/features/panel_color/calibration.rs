use super::{Mode, Table};
use crate::native::{registry, wmi};
use std::path::PathBuf;

type Xy = [f64; 2];
type Vec3 = [f64; 3];
type Basis = [Vec3; 3]; // columns
const D65: Xy = [0.3127, 0.3290];
const SRGB: [Xy; 3] = [[0.640, 0.330], [0.300, 0.600], [0.150, 0.060]];
const P3: [Xy; 3] = [[0.680, 0.320], [0.265, 0.690], [0.150, 0.060]];
const ADOBE: [Xy; 3] = [[0.640, 0.330], [0.210, 0.710], [0.150, 0.060]];

#[derive(Clone, Copy)]
struct Panel {
    primaries: [Xy; 3],
    white: Xy,
}

fn xyz([x, y]: Xy) -> Option<Vec3> {
    (x > 0.0 && y > 0.0 && x + y <= 1.002).then(|| [x / y, 1.0, (1.0 - x - y).max(0.0) / y])
}

fn mix([r, g, b]: Basis, [x, y, z]: Vec3) -> Vec3 {
    std::array::from_fn(|i| r[i] * x + g[i] * y + b[i] * z)
}

fn coordinates([r, g, b]: Basis, v: Vec3) -> Option<Vec3> {
    let det = |a: Vec3, b: Vec3, c: Vec3| {
        a[0] * (b[1] * c[2] - b[2] * c[1]) - a[1] * (b[0] * c[2] - b[2] * c[0])
            + a[2] * (b[0] * c[1] - b[1] * c[0])
    };
    let d = det(r, g, b);
    (d.abs() > 1e-8).then(|| [det(v, g, b) / d, det(r, v, b) / d, det(r, g, v) / d])
}

impl Panel {
    fn basis(self) -> Option<Basis> {
        let [r, g, b] = self.primaries;
        let basis = [xyz(r)?, xyz(g)?, xyz(b)?];
        let weights = coordinates(basis, xyz(self.white)?)?;
        if weights.iter().any(|&w| !(0.001..1.0).contains(&w)) {
            return None;
        }
        Some(std::array::from_fn(|i| basis[i].map(|v| v * weights[i])))
    }

    fn from_edid(data: &[u8]) -> Option<Self> {
        let base = data.get(..128)?;
        if base[..8] != [0, 255, 255, 255, 255, 255, 255, 0]
            || base.iter().fold(0u8, |a, b| a.wrapping_add(*b)) != 0
        {
            return None;
        }
        let value = |i: usize| {
            let low = (base[25 + i / 4] >> (6 - 2 * (i % 4))) & 3;
            ((base[27 + i] as u16) * 4 + low as u16) as f64 / 1024.0
        };
        Some(Self {
            primaries: std::array::from_fn(|i| [value(i * 2), value(i * 2 + 1)]),
            white: [value(6), value(7)],
        })
    }

    // SDR gamut mapping, not a change to the user's ICC or 1D eye-care curve.
    fn map(self, mode: Mode, native_white: bool, n: usize) -> Option<Table> {
        let primaries = match mode {
            Mode::Srgb => SRGB,
            Mode::P3 => P3,
            Mode::Adobe => ADOBE,
            Mode::Native => return None,
        };
        let panel = self.basis()?;
        let target = Self {
            primaries,
            white: if native_white { self.white } else { D65 },
        }
        .basis()?;
        let [r, g, b] = target.map(|v| coordinates(panel, v));
        let transform = [r?, g?, b?];
        let scale = mix(transform, [1.0; 3]).into_iter().fold(0.0, f64::max);
        if !scale.is_finite() || scale <= 0.0 {
            return None;
        }
        let linear: Vec<_> = (0..n)
            .map(|i| (i as f64 / (n - 1) as f64).powf(2.2))
            .collect();
        let mut table = Vec::with_capacity(n.pow(3));
        for &r in &linear {
            for &g in &linear {
                for &b in &linear {
                    table.push(
                        mix(transform, [r, g, b])
                            .map(|v| (v / scale).clamp(0.0, 1.0).powf(1.0 / 2.2)),
                    );
                }
            }
        }
        Some(table)
    }
}

fn samples(body: &str, n: usize) -> Option<Table> {
    let mut tokens = body
        .split([',', ' ', '\n', '\t', '\r'])
        .filter(|s| !s.is_empty());
    let mut channel = || {
        tokens
            .next()?
            .parse::<u16>()
            .ok()
            .filter(|v| *v <= 4095)
            .map(|v| v as f64 / 4095.0)
    };
    let values: Table = (0..n.pow(3))
        .map(|_| Some([channel()?, channel()?, channel()?]))
        .collect::<Option<_>>()?;
    (tokens.next().is_none()
        && values[0].iter().all(|&x| x < 0.1)
        && values.last()?.iter().all(|&x| x > 0.5))
    .then_some(values)
}

fn factory(xml: &str, serial: &str, mode: Mode, native_white: bool, n: usize) -> Option<Table> {
    let doc = roxmltree::Document::parse(xml).ok()?;
    let root = doc.root_element();
    let info = root
        .children()
        .find(|v| v.has_tag_name("DUTInfo_Feature"))?;
    let field = |tag: &str| {
        info.children()
            .find(|v| v.has_tag_name(tag))?
            .text()
            .map(str::trim)
    };
    if field("DUT_SN")? != serial {
        return None;
    }
    if !native_white && mode != Mode::Adobe {
        if let Some(table) = root
            .children()
            .find(|v| v.has_tag_name("GMP_Feature"))
            .and_then(|v| samples(v.text()?, n))
        {
            return Some(table);
        }
    }
    let xy = |tag: &str| {
        let mut parts = field(tag)?.split(',');
        Some([
            parts.next()?.trim().parse().ok()?,
            parts.next()?.trim().parse().ok()?,
        ])
    };
    Panel {
        primaries: [xy("Origin_Red")?, xy("Origin_Green")?, xy("Origin_Blue")?],
        white: xy("Origin_White")?,
    }
    .map(mode, native_white, n)
}

fn from_oem(mode: Mode, native_white: bool, n: usize) -> Option<Table> {
    let dir = PathBuf::from(std::env::var_os("SystemRoot")?).join(r"System32\spool\drivers\color");
    let sn = wmi::bios_serial()?;
    let serial = sn.trim();
    if serial.is_empty()
        || !serial
            .bytes()
            .all(|v| v.is_ascii_alphanumeric() || v == b'-')
    {
        return None;
    }
    let names = if mode == Mode::P3 {
        ["P3", "1"]
    } else {
        ["sRGB", "0"]
    };
    names.into_iter().find_map(|name| {
        let path = dir.join(format!("{serial}_display_factory_calibration_{name}.xml"));
        if path.metadata().ok()?.len() > 2_000_000 {
            return None;
        }
        factory(
            &std::fs::read_to_string(path).ok()?,
            serial,
            mode,
            native_white,
            n,
        )
    })
}

pub(super) fn build(path: &str, mode: Mode, native_white: bool, n: usize) -> Result<Table, String> {
    from_oem(mode, native_white, n)
        .or_else(|| Panel::from_edid(&registry::monitor_edid(path)?)?.map(mode, native_white, n))
        .ok_or_else(|| "No matching panel calibration or valid EDID".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn identity_axis_order_and_white() {
        let panel = Panel {
            primaries: P3,
            white: [0.30, 0.32],
        };
        let table = panel.map(Mode::P3, true, 3).unwrap();
        for (i, rgb) in table.iter().enumerate() {
            for (v, stride) in rgb.iter().zip([9, 3, 1]) {
                assert!((v - ((i / stride) % 3) as f64 / 2.0).abs() < 0.00001);
            }
        }
        assert!(panel.map(Mode::Srgb, false, 3).unwrap()[26]
            .iter()
            .any(|v| *v < 0.999));
        assert!(Panel {
            primaries: [[0.1, 0.2]; 3],
            white: D65
        }
        .basis()
        .is_none());
    }
    #[test]
    fn factory_checks_machine_white_and_precision() {
        let body = (0..8)
            .map(|i| if i == 0 { "0,0,0" } else { "4095,4095,4095" })
            .collect::<Vec<_>>()
            .join(",");
        let xml=format!("<x><DUTInfo_Feature><DUT_SN>abc</DUT_SN></DUTInfo_Feature><GMP_Feature>{body}</GMP_Feature></x>");
        assert_eq!(factory(&xml, "abc", Mode::P3, false, 2).unwrap().len(), 8);
        assert!(factory(&xml, "def", Mode::P3, false, 2).is_none());
        assert!(factory(&xml, "abc", Mode::P3, true, 2).is_none());
        assert!(samples(&body.replace("4095", "4096"), 2).is_none());
        assert!(samples(&body, 3).is_none());
    }

    #[test]
    #[ignore = "reads local factory data; no hardware writes"]
    fn check_local_tables() {
        let pipe = super::super::igcl::Pipe::open().unwrap();
        for mode in [Mode::P3, Mode::Srgb, Mode::Adobe] {
            for white in [false, true] {
                assert_eq!(
                    from_oem(mode, white, pipe.edge).unwrap().len(),
                    pipe.edge.pow(3)
                );
            }
        }
        assert!(
            Panel::from_edid(&registry::monitor_edid(pipe.path()).unwrap())
                .unwrap()
                .basis()
                .is_some()
        );
    }
}

//! Write-ahead receipt outside portable settings. Recover only a table we still own.
use super::{igcl::Pipe, Table};
use crate::native::registry;
use serde::{Deserialize, Serialize};

const KEY: &str = r"Software\HSuperRollback";
const RECEIPT: &str = "PanelLut";
type Packed = Vec<[u16; 3]>;

#[derive(Serialize, Deserialize)]
struct Receipt {
    path: String,
    original: Packed,
    applied: Packed,
    pending: Option<Packed>,
}

fn pack(values: &Table) -> Packed {
    values
        .iter()
        .map(|v| v.map(|x| (x * 65535.0).round() as u16))
        .collect()
}

fn decode(values: &Packed) -> Table {
    values
        .iter()
        .map(|v| v.map(|x| x as f64 / 65535.0))
        .collect()
}

// IGCL quantizes samples on write. Only the unconfirmed transition needs tolerance.
fn matches_write(a: &Packed, b: &Packed) -> bool {
    a.len() == b.len()
        && a.iter()
            .flatten()
            .zip(b.iter().flatten())
            .all(|(x, y)| x.abs_diff(*y) <= 65)
}

impl Receipt {
    fn load() -> Result<Option<Self>, String> {
        registry::try_read_hkcu_string(KEY, RECEIPT)?
            .map(|json| serde_json::from_str(&json).map_err(|e| e.to_string()))
            .transpose()
    }

    fn save(&self) -> Result<(), String> {
        registry::write_hkcu_string(
            KEY,
            RECEIPT,
            Some(&serde_json::to_string(self).map_err(|e| e.to_string())?),
        )
    }

    fn clear() -> Result<(), String> {
        registry::write_hkcu_string(KEY, RECEIPT, None)
    }

    fn owns(&self, live: &Packed) -> bool {
        self.applied == *live
            || self
                .pending
                .as_ref()
                .is_some_and(|p| matches_write(p, live))
    }
}

pub(super) fn apply(pipe: &Pipe, mut target: Option<Table>) -> Result<(), String> {
    let saved = Receipt::load()?;
    if saved.is_none() && target.is_none() {
        return Ok(());
    }
    let live = pack(&pipe.current()?);
    let mut receipt = match saved {
        Some(r) if r.path != pipe.path() || r.original.len() != live.len() => {
            return Err("Calibration belongs to another panel".into())
        }
        Some(r) if r.owns(&live) || r.original == live => r,
        Some(_) if target.is_none() => return Receipt::clear(),
        Some(_) => {
            return Err("Panel colors changed externally. Select Native to release control.".into())
        }
        None => Receipt {
            path: pipe.path().into(),
            original: live.clone(),
            applied: live.clone(),
            pending: None,
        },
    };
    let restoring = target.is_none();
    let values = target.get_or_insert_with(|| decode(&receipt.original));
    let desired = pack(values);
    if (restoring && live != desired) || !matches_write(&desired, &live) {
        receipt.applied = live;
        receipt.pending = Some(desired.clone());
        receipt.save()?;
        pipe.write(values)?;
        receipt.applied = pack(&pipe.current()?);
        if !matches_write(&receipt.applied, &desired) {
            return Err("Panel did not confirm color change".into());
        }
        receipt.pending = None;
        if !restoring {
            receipt.save()?
        }
    }
    if restoring {
        Receipt::clear()?
    }
    Ok(())
}

pub fn release() -> Result<(), String> {
    if Receipt::load()?.is_some() {
        apply(&Pipe::open()?, None)?
    }
    Ok(())
}

#[test]
fn recovery_respects_external_edits_and_interrupted_writes() {
    let mut r = Receipt {
        path: "panel".into(),
        original: vec![[0; 3]],
        applied: vec![[100; 3]],
        pending: Some(vec![[1024; 3]]),
    };
    assert!(r.owns(&vec![[100; 3]]));
    assert!(r.owns(&vec![[1025; 3]]));
    assert!(!r.owns(&vec![[2048; 3]]));
    r.pending = None;
    assert!(!r.owns(&vec![[101; 3]]));
    assert_eq!(pack(&decode(&r.applied)), r.applied);
}

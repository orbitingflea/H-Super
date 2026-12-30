//! Write-ahead receipt outside portable settings. Recover only a table we still own.
use super::{igcl::Pipe, Table};
use crate::native::registry;
use serde::{Deserialize, Serialize};

// HSuperRollback is deleted as a unit when OEM services are re-enabled.
const KEY: &str = r"Software\HSuperPanelRecovery";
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
const LUT_STEP: u16 = 128;

fn matches_write(a: &Packed, b: &Packed) -> bool {
    a.len() == b.len()
        && a.iter()
            .flatten()
            .zip(b.iter().flatten())
            .all(|(x, y)| x.abs_diff(*y) <= LUT_STEP)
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

    fn matches_panel(&self, path: &str, live: &Packed) -> bool {
        self.path == path && self.original.len() == live.len()
    }

    // Ownership follows the actual readback, even if the driver did not
    // reproduce our requested colors. Persist it before reporting a mismatch.
    fn confirm(
        &mut self,
        observed: Packed,
        desired: &Packed,
        persist: impl FnOnce(&Self) -> Result<(), String>,
    ) -> Result<(), String> {
        self.applied = observed;
        self.pending = None;
        persist(self)?;
        if !matches_write(&self.applied, desired) {
            return Err("Panel did not confirm color change".into());
        }
        Ok(())
    }
}

pub(super) enum Request {
    Set(Table),
    Native,
    // A failed switch may release our previous override, but never an ownership conflict.
    Fallback,
}

impl Request {
    fn stale(&self) -> Result<bool, String> {
        match self {
            Self::Set(_) => {
                Err("Panel colors changed externally. Select Native to release control.".into())
            }
            Self::Native => Ok(true),
            Self::Fallback => Ok(false),
        }
    }
}

pub(super) fn apply(pipe: &Pipe, live: Table, request: Request) -> Result<(), String> {
    transition(pipe, live, Receipt::load()?, request)
}

fn transition(
    pipe: &Pipe,
    live: Table,
    saved: Option<Receipt>,
    request: Request,
) -> Result<(), String> {
    if saved.is_none() && !matches!(request, Request::Set(_)) {
        return Ok(());
    }
    let live = pack(&live);
    let mut receipt = match saved {
        Some(r) if r.matches_panel(pipe.path(), &live) && (r.owns(&live) || r.original == live) => {
            r
        }
        // Native also relinquishes a stale receipt after a driver or panel swap.
        Some(_) => {
            return if request.stale()? {
                Receipt::clear()
            } else {
                Ok(())
            }
        }
        None => Receipt {
            path: pipe.path().into(),
            original: live.clone(),
            applied: live.clone(),
            pending: None,
        },
    };
    let restoring = !matches!(request, Request::Set(_));
    let mut values = match request {
        Request::Set(table) => table,
        _ => decode(&receipt.original),
    };
    let desired = pack(&values);
    let observed = if (restoring && live != desired) || !matches_write(&desired, &live) {
        receipt.applied = live;
        receipt.pending = Some(desired.clone());
        receipt.save()?;
        pipe.write(&mut values)?;
        pack(&pipe.current()?)
    } else {
        live
    };
    if receipt.pending.is_some() {
        receipt.confirm(observed, &desired, Receipt::save)?;
    }
    if restoring {
        Receipt::clear()?
    }
    Ok(())
}

pub(super) fn restore(request: Request) -> Result<(), String> {
    if let Some(receipt) = Receipt::load()? {
        let pipe = Pipe::open()?;
        transition(&pipe, pipe.current()?, Some(receipt), request)?;
    }
    Ok(())
}

#[test]
fn white_endpoint_rounding_only_applies_to_write_confirmation() {
    let white = vec![[u16::MAX; 3]];
    assert!(matches_write(&white, &vec![[65407; 3]]));
    assert!(!matches_write(&white, &vec![[65000; 3]]));
    assert!(!matches_write(&white, &vec![]));
}

#[test]
fn mismatched_readback_remains_recoverable_after_restart() {
    let desired = vec![[500; 3]];
    let actual = vec![[900; 3]];
    let mut record = Receipt {
        path: "panel".into(),
        original: vec![[50; 3]],
        applied: vec![[100; 3]],
        pending: Some(desired.clone()),
    };
    let mut stored = String::new();
    let result = record.confirm(actual.clone(), &desired, |r| {
        stored = serde_json::to_string(r).unwrap();
        Ok(())
    });
    assert!(result.is_err());
    let saved: Receipt = serde_json::from_str(&stored).unwrap();
    assert_eq!(saved.original, vec![[50; 3]]);
    assert!(saved.owns(&actual));
    assert!(!saved.owns(&desired));
    assert!(!saved.owns(&vec![[901; 3]]));
}

#[test]
fn stale_receipt_does_not_trap_native_or_take_over_another_panel() {
    assert_eq!(Request::Native.stale(), Ok(true));
    assert_eq!(Request::Fallback.stale(), Ok(false));
    assert!(Request::Set(vec![]).stale().is_err());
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
    assert!(r.matches_panel("panel", &r.applied));
    assert!(!r.matches_panel("new", &r.applied));
    assert!(!r.matches_panel("panel", &vec![[100; 3]; 2]));
    assert!(r.owns(&vec![[1025; 3]]));
    assert!(!r.owns(&vec![[2048; 3]]));
    r.pending = None;
    assert!(!r.owns(&vec![[101; 3]]));
    assert_eq!(pack(&decode(&r.applied)), r.applied);
}

//! Shared private helpers for canonical class hierarchy calculations.

use std::collections::BTreeMap;

const LOGICAL_VECTOR_SLOT_BYTES: usize = 24;

#[derive(Clone, Copy, PartialEq, Eq)]
enum VisitState {
    Visiting,
    Visited,
}

/// Optional resource ceilings for C3 linearization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct C3Limits {
    pub(crate) max_work: usize,
    pub(crate) max_retained_bytes: usize,
}

/// Failure while validating or linearizing a direct-base graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum C3Error {
    Inconsistent {
        class: String,
    },
    Cycle {
        class: String,
        base: String,
    },
    DuplicateBase {
        class: String,
        base: String,
    },
    MissingBase {
        class: String,
        base: String,
    },
    WorkLimitExceeded {
        limit: usize,
    },
    RetainedBytesLimitExceeded {
        limit: usize,
    },
    /// The caller's cooperative checkpoint asked linearization to stop.
    Interrupted,
}

/// Work units between cooperative checkpoints.
const CHECKPOINT_WORK_INTERVAL: usize = 256;

/// Compute C3 MROs, including each class itself, in canonical path order.
///
/// Work counts graph visits and merge comparisons. Retained bytes count path UTF-8
/// bytes copied into intermediate merge sequences and retained MROs, plus a fixed
/// 24-byte logical charge per vector slot. This accounting is target-independent.
pub(crate) fn c3_linearizations(
    direct_bases: &BTreeMap<String, Vec<String>>,
    limits: Option<C3Limits>,
) -> Result<BTreeMap<String, Vec<String>>, C3Error> {
    linearize(direct_bases, limits, None)
}

/// [`c3_linearizations`] that calls `checkpoint` at each work charge reaching a new
/// multiple of 256 cumulative work units; a `false` return stops with
/// [`C3Error::Interrupted`], so callers can enforce wall-time and RSS budgets during long
/// merges.
pub(crate) fn c3_linearizations_with_checkpoint(
    direct_bases: &BTreeMap<String, Vec<String>>,
    limits: Option<C3Limits>,
    checkpoint: &mut dyn FnMut() -> bool,
) -> Result<BTreeMap<String, Vec<String>>, C3Error> {
    linearize(direct_bases, limits, Some(checkpoint))
}

fn linearize(
    direct_bases: &BTreeMap<String, Vec<String>>,
    limits: Option<C3Limits>,
    checkpoint: Option<&mut dyn FnMut() -> bool>,
) -> Result<BTreeMap<String, Vec<String>>, C3Error> {
    let mut budget = Budget {
        limits,
        work: 0,
        retained_bytes: 0,
        checkpoint,
        since_checkpoint: 0,
    };

    for (class, bases) in direct_bases {
        for (index, base) in bases.iter().enumerate() {
            budget.work(1)?;
            for previous in &bases[..index] {
                budget.work(1)?;
                if previous == base {
                    return Err(C3Error::DuplicateBase {
                        class: class.clone(),
                        base: base.clone(),
                    });
                }
            }
            if !direct_bases.contains_key(base) {
                return Err(C3Error::MissingBase {
                    class: class.clone(),
                    base: base.clone(),
                });
            }
        }
    }

    // An explicit enter/exit stack detects cycles without using the Rust call stack.
    let mut state: BTreeMap<&str, VisitState> = BTreeMap::new();
    let mut memo: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for root in direct_bases.keys() {
        if memo.contains_key(root) {
            continue;
        }
        let mut stack = vec![(root.as_str(), false)];
        while let Some((class, exiting)) = stack.pop() {
            budget.work(1)?;
            if memo.contains_key(class) {
                continue;
            }
            if exiting {
                let bases = &direct_bases[class];
                let sequence_count = bases
                    .len()
                    .checked_add(usize::from(!bases.is_empty()))
                    .ok_or_else(|| C3Error::RetainedBytesLimitExceeded {
                        limit: limits.map_or(usize::MAX, |limits| limits.max_retained_bytes),
                    })?;
                budget.retained_vec_slots(sequence_count)?;
                let mut sequences = Vec::with_capacity(sequence_count);
                for base in bases {
                    let mro = memo.get(base).expect("base scheduled before class exit");
                    budget.retained_vec_slots(mro.len())?;
                    budget.retained_paths(mro)?;
                    sequences.push(mro.clone());
                }
                if !bases.is_empty() {
                    budget.retained_vec_slots(bases.len())?;
                    budget.retained_paths(bases)?;
                    sequences.push(bases.clone());
                }
                let merged = merge(sequences, class, &mut budget)?;
                let mro_count = merged.len().checked_add(1).ok_or_else(|| {
                    C3Error::RetainedBytesLimitExceeded {
                        limit: limits.map_or(usize::MAX, |limits| limits.max_retained_bytes),
                    }
                })?;
                budget.retained_vec_slots(mro_count)?;
                let mut mro = Vec::with_capacity(mro_count);
                budget.retained_bytes(class.len())?;
                mro.push(class.to_owned());
                for path in merged {
                    budget.retained_bytes(path.len())?;
                    mro.push(path);
                }
                budget.retained_bytes(class.len())?;
                memo.insert(class.to_owned(), mro);
                state.insert(class, VisitState::Visited);
                continue;
            }

            match state.get(class).copied() {
                Some(VisitState::Visiting) => {
                    let parent = stack.last().map_or(class, |(parent, _)| *parent);
                    return Err(C3Error::Cycle {
                        class: parent.to_owned(),
                        base: class.to_owned(),
                    });
                }
                Some(VisitState::Visited) => continue,
                _ => {}
            }
            state.insert(class, VisitState::Visiting);
            stack.push((class, true));
            let bases_in_reverse_order = direct_bases[class].iter().rev();
            for base in bases_in_reverse_order {
                budget.work(1)?;
                match state.get(base.as_str()).copied() {
                    Some(VisitState::Visiting) => {
                        return Err(C3Error::Cycle {
                            class: class.to_owned(),
                            base: base.clone(),
                        });
                    }
                    Some(VisitState::Visited) => {}
                    _ => stack.push((base, false)),
                }
            }
        }
    }
    Ok(memo)
}

fn merge(
    mut sequences: Vec<Vec<String>>,
    class: &str,
    budget: &mut Budget<'_>,
) -> Result<Vec<String>, C3Error> {
    let mut result_capacity = 0usize;
    for sequence in &sequences {
        budget.work(1)?;
        result_capacity = result_capacity.checked_add(sequence.len()).ok_or_else(|| {
            C3Error::RetainedBytesLimitExceeded {
                limit: budget
                    .limits
                    .map_or(usize::MAX, |limits| limits.max_retained_bytes),
            }
        })?;
    }
    budget.retained_vec_slots(result_capacity)?;
    let mut result = Vec::with_capacity(result_capacity);
    loop {
        budget.work(sequences.len())?;
        sequences.retain(|sequence| !sequence.is_empty());
        if sequences.is_empty() {
            return Ok(result);
        }
        let mut selected = None;
        'candidates: for sequence in &sequences {
            let Some(candidate) = sequence.first() else {
                continue;
            };
            budget.work(1)?;
            for other in &sequences {
                let remaining = other.iter().skip(1);
                for tail in remaining {
                    budget.work(1)?;
                    if tail == candidate {
                        continue 'candidates;
                    }
                }
            }
            budget.retained_bytes(candidate.len())?;
            selected = Some(candidate.clone());
            break;
        }
        let head = selected.ok_or_else(|| C3Error::Inconsistent {
            class: class.to_owned(),
        })?;
        for sequence in &mut sequences {
            if sequence.first() == Some(&head) {
                budget.work(sequence.len())?;
                sequence.remove(0);
            }
        }
        result.push(head);
    }
}

struct Budget<'a> {
    limits: Option<C3Limits>,
    work: usize,
    retained_bytes: usize,
    checkpoint: Option<&'a mut dyn FnMut() -> bool>,
    since_checkpoint: usize,
}

impl Budget<'_> {
    fn work(&mut self, amount: usize) -> Result<(), C3Error> {
        if let Some(checkpoint) = self.checkpoint.as_mut() {
            self.since_checkpoint = self.since_checkpoint.saturating_add(amount);
            if self.since_checkpoint >= CHECKPOINT_WORK_INTERVAL {
                // Carry the remainder so checks stay on multiples of the interval in
                // cumulative work; a charge spanning several multiples checks once,
                // before the work it charges runs.
                self.since_checkpoint %= CHECKPOINT_WORK_INTERVAL;
                if !checkpoint() {
                    return Err(C3Error::Interrupted);
                }
            }
        }
        let Some(limits) = self.limits else {
            self.work = self.work.saturating_add(amount);
            return Ok(());
        };
        self.work = self
            .work
            .checked_add(amount)
            .ok_or(C3Error::WorkLimitExceeded {
                limit: limits.max_work,
            })?;
        if self.work > limits.max_work {
            return Err(C3Error::WorkLimitExceeded {
                limit: limits.max_work,
            });
        }
        Ok(())
    }

    fn retained_bytes(&mut self, amount: usize) -> Result<(), C3Error> {
        let Some(limits) = self.limits else {
            self.retained_bytes = self.retained_bytes.saturating_add(amount);
            return Ok(());
        };
        self.retained_bytes =
            self.retained_bytes
                .checked_add(amount)
                .ok_or(C3Error::RetainedBytesLimitExceeded {
                    limit: limits.max_retained_bytes,
                })?;
        if self.retained_bytes > limits.max_retained_bytes {
            return Err(C3Error::RetainedBytesLimitExceeded {
                limit: limits.max_retained_bytes,
            });
        }
        Ok(())
    }

    fn retained_vec_slots(&mut self, count: usize) -> Result<(), C3Error> {
        let bytes = count
            .checked_mul(LOGICAL_VECTOR_SLOT_BYTES)
            .ok_or_else(|| C3Error::RetainedBytesLimitExceeded {
                limit: self
                    .limits
                    .map_or(usize::MAX, |limits| limits.max_retained_bytes),
            })?;
        self.retained_bytes(bytes)
    }

    fn retained_paths(&mut self, paths: &[String]) -> Result<(), C3Error> {
        if self.limits.is_none() {
            return Ok(());
        }
        let bytes = paths.iter().try_fold(0usize, |sum, path| {
            sum.checked_add(path.len())
                .ok_or_else(|| C3Error::RetainedBytesLimitExceeded {
                    limit: self
                        .limits
                        .map_or(usize::MAX, |limits| limits.max_retained_bytes),
                })
        })?;
        self.retained_bytes(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(entries: &[(&str, &[&str])]) -> BTreeMap<String, Vec<String>> {
        entries
            .iter()
            .map(|(class, bases)| {
                (
                    (*class).to_owned(),
                    bases.iter().map(|base| (*base).to_owned()).collect(),
                )
            })
            .collect()
    }

    #[test]
    fn linearizes_c3_diamond_nearest_first() {
        let result = c3_linearizations(
            &graph(&[("A", &[]), ("B", &["A"]), ("C", &["A"]), ("D", &["B", "C"])]),
            None,
        )
        .unwrap();
        assert_eq!(result["D"], ["D", "B", "C", "A"]);
    }

    #[test]
    fn reports_inconsistent_order_and_cycles() {
        let inconsistent = graph(&[
            ("O", &[]),
            ("X", &["O"]),
            ("Y", &["O"]),
            ("A", &["X", "Y"]),
            ("B", &["Y", "X"]),
            ("Z", &["A", "B"]),
        ]);
        assert_eq!(
            c3_linearizations(&inconsistent, None),
            Err(C3Error::Inconsistent {
                class: "Z".to_owned()
            }),
        );

        let cycle = graph(&[("A", &["B"]), ("B", &["A"])]);
        assert!(matches!(
            c3_linearizations(&cycle, None),
            Err(C3Error::Cycle { .. })
        ));

        let missing = graph(&[("A", &["Unknown"])]);
        assert_eq!(
            c3_linearizations(&missing, None),
            Err(C3Error::MissingBase {
                class: "A".to_owned(),
                base: "Unknown".to_owned(),
            })
        );

        let duplicate = graph(&[("O", &[]), ("A", &["O", "O"])]);
        assert_eq!(
            c3_linearizations(&duplicate, None),
            Err(C3Error::DuplicateBase {
                class: "A".to_owned(),
                base: "O".to_owned(),
            })
        );
    }

    #[test]
    fn enforces_work_and_retained_byte_limits() {
        let direct = graph(&[("A", &[]), ("B", &["A"])]);
        assert!(matches!(
            c3_linearizations(
                &direct,
                Some(C3Limits {
                    max_work: 1,
                    max_retained_bytes: usize::MAX
                })
            ),
            Err(C3Error::WorkLimitExceeded { .. })
        ));
        assert!(matches!(
            c3_linearizations(
                &direct,
                Some(C3Limits {
                    max_work: usize::MAX,
                    max_retained_bytes: 1
                })
            ),
            Err(C3Error::RetainedBytesLimitExceeded { .. })
        ));

        let root = graph(&[("A", &[])]);
        assert!(
            c3_linearizations(
                &root,
                Some(C3Limits {
                    max_work: 2,
                    max_retained_bytes: 26,
                })
            )
            .is_ok()
        );
        assert!(matches!(
            c3_linearizations(
                &root,
                Some(C3Limits {
                    max_work: 2,
                    max_retained_bytes: 25,
                })
            ),
            Err(C3Error::RetainedBytesLimitExceeded { limit: 25 })
        ));
        assert!(matches!(
            c3_linearizations(
                &root,
                Some(C3Limits {
                    max_work: 1,
                    max_retained_bytes: 26,
                })
            ),
            Err(C3Error::WorkLimitExceeded { limit: 1 })
        ));
    }

    fn wide_diamond(width: usize) -> BTreeMap<String, Vec<String>> {
        let mut graph = BTreeMap::new();
        graph.insert("root".to_owned(), Vec::new());
        let mids = (0..width)
            .map(|index| format!("mid{index:03}"))
            .collect::<Vec<_>>();
        for mid in &mids {
            graph.insert(mid.clone(), vec!["root".to_owned()]);
        }
        graph.insert("leaf".to_owned(), mids);
        graph
    }

    #[test]
    fn checkpoint_runs_periodically_and_can_interrupt_linearization() {
        let graph = wide_diamond(64);
        let mut calls = 0_usize;
        let result = c3_linearizations_with_checkpoint(&graph, None, &mut || {
            calls += 1;
            true
        })
        .unwrap();
        assert_eq!(result, c3_linearizations(&graph, None).unwrap());
        assert!(
            calls > 1,
            "a wide merge must reach several checkpoints, saw {calls}"
        );

        let mut calls_before_stop = 0_usize;
        assert_eq!(
            c3_linearizations_with_checkpoint(&graph, None, &mut || {
                calls_before_stop += 1;
                calls_before_stop < 2
            }),
            Err(C3Error::Interrupted)
        );
        assert_eq!(calls_before_stop, 2);
    }

    #[test]
    fn checkpoint_cadence_is_exactly_every_256_work_units() {
        let mut calls = 0_usize;
        let mut checkpoint = || {
            calls += 1;
            true
        };
        {
            let mut budget = Budget {
                limits: None,
                work: 0,
                retained_bytes: 0,
                checkpoint: Some(&mut checkpoint),
                since_checkpoint: 0,
            };
            for _ in 0..255 {
                budget.work(1).unwrap();
            }
            assert_eq!(budget.since_checkpoint, 255);
            budget.work(1).unwrap();
            assert_eq!(budget.since_checkpoint, 0);
            for _ in 0..767 {
                budget.work(1).unwrap();
            }
            assert_eq!(budget.since_checkpoint, 255);
            // A batched charge crossing the interval checkpoints once and carries the
            // remainder, so the next check stays on the next multiple of 256.
            budget.work(300).unwrap();
            assert_eq!(budget.work, 1_323);
            assert_eq!(budget.since_checkpoint, 1_323 % 256);
            for _ in 0..(1_536 - 1_323 - 1) {
                budget.work(1).unwrap();
            }
            assert_eq!(budget.since_checkpoint, 255);
            budget.work(1).unwrap();
            assert_eq!(budget.since_checkpoint, 0);
        }
        assert_eq!(calls, 1 + 2 + 1 + 1);
    }
}

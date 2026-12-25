//! `backend_ref` strings and the bounded store of retained element handles
//! they address.
//!
//! A reference names one element of one tree read:
//! `ax:pid=<pid>;gen=<read generation>;idx=<element_index>`. Generations are
//! process-unique, so a reference never silently resolves to an element of a
//! different read.

use std::collections::VecDeque;

use sky_cua_platform::process::darwin::ProcessGeneration;

use super::identity::Stamp;

const PREFIX: &str = "ax:";

/// Tree reads retained per target process. More than one so an action can
/// still address an element of the snapshot taken just before a verification
/// snapshot.
pub(crate) const READS_PER_PROCESS: usize = 3;
/// Tree reads retained across all processes.
pub(crate) const READS_TOTAL: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AxRef {
    pub pid: i32,
    pub generation: u64,
    pub index: usize,
}

impl AxRef {
    pub(crate) fn format(&self) -> String {
        format!(
            "{PREFIX}pid={};gen={};idx={}",
            self.pid, self.generation, self.index
        )
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        let rest = value.strip_prefix(PREFIX)?;
        let (mut pid, mut generation, mut index) = (None, None, None);
        for part in rest.split(';') {
            let (key, value) = part.split_once('=')?;
            match key {
                "pid" => pid = value.parse().ok(),
                "gen" => generation = value.parse().ok(),
                "idx" => index = value.parse().ok(),
                _ => return None,
            }
        }
        Some(Self {
            pid: pid?,
            generation: generation?,
            index: index?,
        })
    }
}

pub(crate) fn is_ax_ref(value: &str) -> bool {
    AxRef::parse(value).is_some()
}

/// Retained handles of recent tree reads, oldest first.
pub(crate) struct RefStore<H> {
    reads: VecDeque<RetainedRead<H>>,
}

struct RetainedRead<H> {
    pid: i32,
    generation: u64,
    handles: Vec<H>,
    stamps: Vec<Stamp>,
    owner: ProcessGeneration,
}

impl<H> Default for RefStore<H> {
    fn default() -> Self {
        Self {
            reads: VecDeque::new(),
        }
    }
}

impl<H: Clone> RefStore<H> {
    pub(crate) fn insert(
        &mut self,
        owner: ProcessGeneration,
        generation: u64,
        handles: Vec<H>,
        stamps: Vec<Stamp>,
    ) {
        let pid = owner.pid as i32;
        self.reads
            .retain(|read| read.pid != pid || read.owner == owner);
        self.reads.push_back(RetainedRead {
            pid,
            generation,
            handles,
            owner,
            stamps,
        });
        while self.reads.iter().filter(|read| read.pid == pid).count() > READS_PER_PROCESS {
            if let Some(oldest) = self.reads.iter().position(|read| read.pid == pid) {
                self.reads.remove(oldest);
            }
        }
        while self.reads.len() > READS_TOTAL {
            self.reads.pop_front();
        }
    }

    pub(super) fn bound(&self, reference: &AxRef) -> Option<(H, Stamp, ProcessGeneration)> {
        let read = self
            .reads
            .iter()
            .find(|r| r.pid == reference.pid && r.generation == reference.generation)?;
        let handle = read.handles.get(reference.index)?;
        Some((
            handle.clone(),
            read.stamps.get(reference.index)?.clone(),
            read.owner,
        ))
    }

    pub(crate) fn get(&self, reference: &AxRef) -> Option<H> {
        self.reads
            .iter()
            .rev()
            .find(|read| read.pid == reference.pid && read.generation == reference.generation)
            .and_then(|read| read.handles.get(reference.index))
            .inspect(|_| {
                sky_cua_platform::effect_trace::record(
                    0,
                    sky_cua_platform::effect_trace::Event::CacheHit,
                )
            })
            .cloned()
    }

    /// Every handle and stamp of one read.
    pub(super) fn read(&self, pid: i32, generation: u64) -> Option<(Vec<H>, Vec<Stamp>)> {
        self.reads
            .iter()
            .find(|read| read.pid == pid && read.generation == generation)
            .map(|read| (read.handles.clone(), read.stamps.clone()))
    }

    /// The handles of the first read of `pid` that started after `generation`.
    pub(super) fn first_after(&self, pid: i32, generation: u64) -> &[H] {
        self.reads
            .iter()
            .find(|read| read.pid == pid && read.generation > generation)
            .map_or(&[], |read| &read.handles)
    }

    pub(super) fn remove(&mut self, pid: i32, generation: u64) {
        self.reads
            .retain(|read| read.pid != pid || read.generation != generation);
    }

    pub(crate) fn clear(&mut self) {
        self.reads.clear();
    }

    pub(crate) fn len(&self) -> usize {
        self.reads.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_round_trip_and_reject_foreign_strings() {
        let reference = AxRef {
            pid: 900,
            generation: 7,
            index: 12,
        };
        let text = reference.format();
        assert_eq!(text, "ax:pid=900;gen=7;idx=12");
        assert_eq!(AxRef::parse(&text), Some(reference));
        assert!(is_ax_ref(&text));
        assert!(!is_ax_ref("uia:hwnd=0x2a;path=0/1"));
        assert!(!is_ax_ref(":1.42:/org/a11y/atspi/accessible/12"));
        assert!(!is_ax_ref("ax:pid=1;gen=2"));
        assert!(!is_ax_ref("ax:pid=1;gen=2;idx=x"));
        assert!(!is_ax_ref("ax:pid=1;gen=2;idx=3;extra=4"));
    }

    fn process(pid: u32) -> ProcessGeneration {
        ProcessGeneration {
            pid,
            started_at_micros: 10,
        }
    }

    #[test]
    fn pid_reuse_evicts_the_previous_incarnation_even_at_the_same_index() {
        let mut store = RefStore::default();
        let mut owner = process(1);
        store.insert(owner, 1, vec!["7"], vec![Stamp::default()]);
        let mut key = AxRef {
            pid: 1,
            generation: 1,
            index: 0,
        };
        assert_eq!(store.bound(&key).unwrap().0, "7");
        owner.started_at_micros += 1;
        store.insert(owner, 2, vec!["%"], vec![Stamp::default()]);
        assert!(store.bound(&key).is_none());
        assert!(store.get(&key).is_none());
        key.generation = 2;
        assert_eq!(store.bound(&key).unwrap().0, "%");
    }

    #[test]
    fn released_candidates_never_evict_the_last_valid_read_or_a_drag_source() {
        let mut store = RefStore::default();
        for pid in 10..10 + READS_TOTAL as u32 - 4 {
            store.insert(
                process(pid),
                u64::from(pid),
                vec![0],
                vec![Stamp::default()],
            );
        }
        // The process is at its own limit, and the store is full.
        for generation in 1..=3 {
            store.insert(
                process(1),
                generation,
                vec![generation],
                vec![Stamp::default()],
            );
        }
        store.insert(process(2), 100, vec![100], vec![Stamp::default()]);
        assert_eq!(store.len(), READS_TOTAL);
        let valid = [(1, 3), (2, 100)];

        for generation in 1_000..1_100 {
            for pid in [1, 2, 3] {
                store.insert(process(pid), generation, vec![0], vec![Stamp::default()]);
                store.remove(pid as i32, generation);
                for (pid, generation) in valid {
                    assert!(store.read(pid, generation).is_some(), "{pid} {generation}");
                }
            }
        }
        assert!(store.len() <= READS_TOTAL);
    }

    #[test]
    fn store_keeps_recent_reads_per_process_and_overall() {
        let mut store = RefStore::default();
        for generation in 1..=5 {
            store.insert(
                process(1),
                generation,
                vec![generation * 10],
                vec![Stamp::default()],
            );
        }
        assert_eq!(store.len(), READS_PER_PROCESS);
        let lookup = |store: &RefStore<u64>, pid, generation| {
            store.get(&AxRef {
                pid,
                generation,
                index: 0,
            })
        };
        assert_eq!(lookup(&store, 1, 2), None);
        assert_eq!(lookup(&store, 1, 3), Some(30));
        assert_eq!(lookup(&store, 1, 5), Some(50));

        for pid in 2..40 {
            store.insert(
                process(pid),
                100 + pid as u64,
                vec![pid as u64],
                vec![Stamp::default()],
            );
        }
        assert_eq!(store.len(), READS_TOTAL);
        assert_eq!(lookup(&store, 1, 5), None);
        assert_eq!(lookup(&store, 39, 139), Some(39));
        assert_eq!(
            store.get(&AxRef {
                pid: 39,
                generation: 139,
                index: 1
            }),
            None
        );
        store.clear();
        assert_eq!(store.len(), 0);
    }
}

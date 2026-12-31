//! Explicit memory ceilings and opt-in allocation statistics.
//!
//! The budgets below are the published ceilings checked by the CI memory gate
//! (`scripts/check_memory_budget.sh`) and recorded in
//! `benchmarks/receipts/memory-budget.json`:
//!
//! - [`CLI_JSON_50KB_PEAK_RSS_BUDGET_BYTES`]: a cold CLI process tokenizing a
//!   ~50 KB JSON document with one loaded language pair must stay below 20 MiB
//!   peak RSS (measured ~12.4 MiB for semalume-rs 0.1.42).
//! - [`IN_PROCESS_PER_LANGUAGE_BUDGET_BYTES`]: resident memory ceiling per
//!   loaded language pair in a long-lived library process.
//! - [`WASM_LINEAR_MEMORY_BUDGET_BYTES`]: linear-memory ceiling for a wasm
//!   runtime instance tokenizing the same 50 KB JSON workload with one loaded
//!   language pair.
//! - [`ARTIFACT_BUNDLE_BUDGET_BYTES`]: ceiling for the complete runtime
//!   artifact bundle (all languages) recorded by `grammars/receipts/load-budget.json`.
//!
//! [`CountingAllocator`] is an opt-in `GlobalAlloc` wrapper that tracks live,
//! peak, and total allocations. Enable the `memory-stats` cargo feature to
//! install it in the CLI and set `SEMALUME_MEMORY_STATS=1` to print a
//! `semalume.memory-stats` JSON line on stderr; library consumers can install
//! it as their global allocator and call [`snapshot`].

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use serde::{Deserialize, Serialize};

/// 20 MiB ceiling for a ~50 KB JSON CLI tokenize workload.
pub const CLI_JSON_50KB_PEAK_RSS_BUDGET_BYTES: usize = 20 * 1024 * 1024;
/// 32 MiB per loaded language pair in an in-process library runtime.
pub const IN_PROCESS_PER_LANGUAGE_BUDGET_BYTES: usize = 32 * 1024 * 1024;
/// 32 MiB linear-memory ceiling for a wasm instance with one loaded language.
pub const WASM_LINEAR_MEMORY_BUDGET_BYTES: usize = 32 * 1024 * 1024;
/// 48 MiB ceiling for the complete 732-language runtime artifact bundle.
pub const ARTIFACT_BUNDLE_BUDGET_BYTES: usize = 48 * 1024 * 1024;

static ALLOCATED: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static ALLOCATIONS: AtomicU64 = AtomicU64::new(0);
static DEALLOCATIONS: AtomicU64 = AtomicU64::new(0);
static REALLOCATIONS: AtomicU64 = AtomicU64::new(0);

/// Allocation statistics captured from [`CountingAllocator`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryStats {
    pub allocated_bytes: usize,
    pub peak_allocated_bytes: usize,
    pub allocations: u64,
    pub deallocations: u64,
    pub reallocations: u64,
}

impl MemoryStats {
    pub fn to_value(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }
}

/// Returns the current allocation counters (zero unless [`CountingAllocator`]
/// is installed as the process global allocator).
pub fn snapshot() -> MemoryStats {
    MemoryStats {
        allocated_bytes: ALLOCATED.load(Ordering::Relaxed),
        peak_allocated_bytes: PEAK.load(Ordering::Relaxed),
        allocations: ALLOCATIONS.load(Ordering::Relaxed),
        deallocations: DEALLOCATIONS.load(Ordering::Relaxed),
        reallocations: REALLOCATIONS.load(Ordering::Relaxed),
    }
}

/// Resets the peak counter to the current live allocation size.
pub fn reset_peak() {
    PEAK.store(ALLOCATED.load(Ordering::Relaxed), Ordering::Relaxed);
}

fn record_alloc(size: usize) {
    let live = ALLOCATED.fetch_add(size, Ordering::Relaxed) + size;
    PEAK.fetch_max(live, Ordering::Relaxed);
    ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
}

fn record_dealloc(size: usize) {
    let _ = ALLOCATED.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |live| {
        Some(live.saturating_sub(size))
    });
    DEALLOCATIONS.fetch_add(1, Ordering::Relaxed);
}

/// Opt-in global allocator wrapper that counts allocations without changing
/// allocation behavior.
pub struct CountingAllocator;

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let pointer = System.alloc(layout);
        if !pointer.is_null() {
            record_alloc(layout.size());
        }
        pointer
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let pointer = System.alloc_zeroed(layout);
        if !pointer.is_null() {
            record_alloc(layout.size());
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        System.dealloc(pointer, layout);
        record_dealloc(layout.size());
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let new_pointer = System.realloc(pointer, layout, new_size);
        if !new_pointer.is_null() {
            record_dealloc(layout.size());
            record_alloc(new_size);
            REALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        }
        new_pointer
    }
}

/// Budget evaluation result for one measured peak RSS value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetReport {
    pub workload: String,
    pub peak_rss_bytes: usize,
    pub budget_bytes: usize,
    pub within_budget: bool,
}

/// Compares a measured CLI peak RSS value with the published 50 KB JSON budget.
pub fn check_cli_json_budget(peak_rss_bytes: usize) -> BudgetReport {
    BudgetReport {
        workload: "cli-json-50kb".to_string(),
        peak_rss_bytes,
        budget_bytes: CLI_JSON_50KB_PEAK_RSS_BUDGET_BYTES,
        within_budget: peak_rss_bytes <= CLI_JSON_50KB_PEAK_RSS_BUDGET_BYTES,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budgets_are_documented_and_cli_check_enforces_the_ceiling() {
        assert_eq!(CLI_JSON_50KB_PEAK_RSS_BUDGET_BYTES, 20 * 1024 * 1024);
        assert!(WASM_LINEAR_MEMORY_BUDGET_BYTES >= 16 * 1024 * 1024);
        assert!(IN_PROCESS_PER_LANGUAGE_BUDGET_BYTES >= WASM_LINEAR_MEMORY_BUDGET_BYTES);
        assert!(ARTIFACT_BUNDLE_BUDGET_BYTES >= CLI_JSON_50KB_PEAK_RSS_BUDGET_BYTES);
        let ok = check_cli_json_budget(12_976_128);
        assert!(ok.within_budget);
        assert_eq!(ok.budget_bytes, CLI_JSON_50KB_PEAK_RSS_BUDGET_BYTES);
        let over = check_cli_json_budget(CLI_JSON_50KB_PEAK_RSS_BUDGET_BYTES + 1);
        assert!(!over.within_budget);
        let value = snapshot().to_value();
        assert!(value.get("peak_allocated_bytes").is_some());
    }
}

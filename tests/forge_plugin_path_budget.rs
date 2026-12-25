use std::{
    alloc::{GlobalAlloc, Layout, System},
    fs,
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
};

use camino::Utf8Path;
use gold_band::{config::SkillSource, skill::claude_plugin::scan_plugin_root};
use serde_json::json;

// Keep this integration target isolated: measure gross requested bytes, not RSS or elapsed time.
#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;
static BYTES: AtomicUsize = AtomicUsize::new(0);
struct CountingAllocator;

// SAFETY: every operation forwards the original arguments to System; counting never allocates.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        BYTES.fetch_add(layout.size(), Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        BYTES.fetch_add(layout.size(), Relaxed);
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        BYTES.fetch_add(size, Relaxed);
        unsafe { System.realloc(ptr, layout, size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[test]
fn manifest_paths_are_bounded_before_construction() {
    let temp = tempfile::tempdir().unwrap();
    let root = Utf8Path::from_path(temp.path()).unwrap();
    fs::create_dir(root.join(".claude-plugin")).unwrap();
    let manifest = root.join(".claude-plugin/plugin.json");
    let scan = || scan_plugin_root(root, SkillSource::Project);

    let mut worst = 0;
    for depth in [512, 1024, 2048] {
        let data = json!({"name":"measure", "skills":format!("{}x", "a/".repeat(depth))});
        fs::write(&manifest, data.to_string()).unwrap();
        let plugin = scan();
        assert!(!plugin.unavailable && plugin.assets.is_empty());
        let mut samples = [0; 3];
        for bytes in &mut samples {
            let before = BYTES.load(Relaxed);
            std::hint::black_box(scan());
            *bytes = BYTES.load(Relaxed).wrapping_sub(before);
        }
        samples.sort_unstable();
        println!("depth={depth} gross_alloc_bytes={}", samples[1]);
        worst = worst.max(samples[1]);
    }

    assert!(
        worst < 256 * 1024,
        "unbounded manifest path allocations: {worst}"
    );

    // Both over-budget declarations point to real files, so a missing file can't mask acceptance.
    fs::create_dir_all(root.join("d/".repeat(16))).unwrap();
    let accepted = format!("{}ok.md", "d/".repeat(15));
    let too_deep = format!("{}deep.md", "d/".repeat(16));
    fs::write(root.join(&accepted), "ok").unwrap();
    fs::write(root.join(&too_deep), "deep").unwrap();
    fs::write(root.join("d/界.md"), "body").unwrap();
    let at_limit = format!("d{}界.md", "/".repeat(1024 - "d界.md".len()));
    let data = json!({
        "commands": {
            "allowed": {"source": at_limit},
            "oversized": {"source": format!("./{at_limit}")},
        },
        "agents": [format!("./{accepted}"), too_deep],
    });
    fs::write(&manifest, data.to_string()).unwrap();
    let plugin = scan();
    assert!(!plugin.unavailable);
    let names: Vec<_> = plugin
        .assets
        .iter()
        .map(|asset| asset.name.as_str())
        .collect();
    assert_eq!(names, ["allowed", "ok"]);
}

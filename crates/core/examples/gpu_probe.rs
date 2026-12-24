//! GPU 真实计数器冒烟：cargo run -p tml-core --example gpu_probe
//! 加 --memory 逐卡核对按需显存明细，输出仅含汇总，便于无显卡的虚拟机复用。
fn main() {
    let mut sampler = tml_core::Sampler::default();
    if std::env::args().any(|s| s == "--memory") {
        sampler.sample();
        let first = sampler.sample();
        assert!(first.gpu_memory.is_none());
        println!("显卡数={}", first.gpus.len());
        for (index, gpu) in first.gpus.iter().enumerate() {
            let request = tml_core::GpuMemoryRequest { id: gpu.id.clone(), generation: index as u64 };
            sampler.track_gpu_memory(Some(request.clone()));
            assert!(sampler.sample_scope(tml_core::Scope::Metrics).gpu_memory.is_none());
            let sample = sampler.sample();
            let detail = sample.gpu_memory.unwrap();
            assert_eq!(detail.request, request);
            for row in &detail.entries {
                assert!(sample.snapshot.processes.iter().any(|p| p.key == row.key));
                assert!(row.dedicated > Some(0) || row.shared > Some(0));
            }
            println!("GPU {index} 明细行={} 双项有效={} 状态={:?}", detail.entries.len(),
                detail.entries.iter().filter(|r| r.total().is_some()).count(), detail.error);
            sampler.track_gpu_memory(None);
            assert!(sampler.sample().gpu_memory.is_none());
        }
        return;
    }
    for _ in 0..5 {
        let sample = sampler.sample_scope(tml_core::Scope::Metrics);
        println!("{:?}", sample.gpus);
        for gpu in sample.gpus {
            assert!(gpu.usage.is_none_or(|v| (0.0..=100.0).contains(&v)));
            assert!(gpu.dedicated.is_none_or(|v| v.is_finite() && v >= 0.0));
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}

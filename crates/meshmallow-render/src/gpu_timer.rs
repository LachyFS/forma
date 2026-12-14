//! GPU timestamps around compute passes, on adapters with `TIMESTAMP_QUERY`.
//!
//! Each measured pass gets a start and an end timestamp. The renderer
//! resolves them into the tail of a readback buffer it maps anyway, so
//! measuring adds no extra wait. Without the feature (some browsers) every
//! reading is `None`.

/// Passes one submission can measure: a batch of samples and the denoiser's.
pub(crate) const TIMED_PASSES: u32 = crate::portable::MAX_BATCH + crate::gpu_denoise::PASSES;
/// Bytes the timer appends to a readback buffer.
pub(crate) const TIMER_BYTES: u64 = 16 * TIMED_PASSES as u64;

pub(crate) struct GpuTimer {
    queries: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    period_ns: f64,
}

impl GpuTimer {
    /// The feature to request when the adapter offers it.
    pub fn feature(adapter: &wgpu::Adapter) -> wgpu::Features {
        adapter.features() & wgpu::Features::TIMESTAMP_QUERY
    }

    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Option<Self> {
        if !device.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
            return None;
        }
        let period_ns = f64::from(queue.get_timestamp_period());
        if period_ns.is_nan() || period_ns <= 0.0 {
            return None;
        }
        Some(Self {
            queries: device.create_query_set(&wgpu::QuerySetDescriptor {
                label: Some("Meshmallow pass timestamps"),
                ty: wgpu::QueryType::Timestamp,
                count: 2 * TIMED_PASSES,
            }),
            resolve: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Meshmallow resolved timestamps"),
                size: TIMER_BYTES,
                usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            }),
            period_ns,
        })
    }

    /// Timestamp writes at the start and end of measured pass `pass`.
    pub fn writes(&self, pass: u32) -> wgpu::ComputePassTimestampWrites<'_> {
        wgpu::ComputePassTimestampWrites {
            query_set: &self.queries,
            beginning_of_pass_write_index: Some(2 * pass),
            end_of_pass_write_index: Some(2 * pass + 1),
        }
    }

    /// Copy the timestamps of passes `0..passes` to `readback` at `offset`,
    /// after the passes.
    pub fn resolve(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        readback: &wgpu::Buffer,
        offset: u64,
        passes: u32,
    ) {
        encoder.resolve_query_set(&self.queries, 0..2 * passes, &self.resolve, 0);
        encoder.copy_buffer_to_buffer(&self.resolve, 0, readback, offset, 16 * u64::from(passes));
    }

    /// Milliseconds of pass `pass` in `bytes` (what `resolve` copied), if
    /// both its timestamps were written.
    fn pass_milliseconds(&self, bytes: &[u8], pass: u32) -> Option<f64> {
        let (stamps, _) = bytes.as_chunks::<8>();
        let pair = stamps.get(2 * pass as usize..2 * pass as usize + 2)?;
        let [start, end] = [pair[0], pair[1]].map(u64::from_le_bytes);
        let ticks = end.checked_sub(start).filter(|&t| t > 0)?;
        Some(ticks as f64 * self.period_ns * 1e-6)
    }

    /// Summed milliseconds of `passes`, or `None` if any lacks timestamps.
    pub fn milliseconds(&self, bytes: &[u8], passes: std::ops::Range<u32>) -> Option<f64> {
        passes.map(|pass| self.pass_milliseconds(bytes, pass)).sum()
    }

    /// Summed milliseconds of `passes` that repeat the same work (samples),
    /// estimated from those with timestamps. Apple GPUs now and then leave
    /// a pass's timestamps unwritten; `None` if most are missing.
    pub fn repeated_milliseconds(&self, bytes: &[u8], passes: std::ops::Range<u32>) -> Option<f64> {
        let count = passes.len();
        let measured: Vec<f64> = passes
            .filter_map(|pass| self.pass_milliseconds(bytes, pass))
            .collect();
        (measured.len() * 2 > count)
            .then(|| measured.iter().sum::<f64>() * count as f64 / measured.len() as f64)
    }
}

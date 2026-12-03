//! Prototype of ordered mesh dispatch fusion, not enabled for title execution.
//!
//! Combining ExecuteIndirect calls still leaves individual hardware dispatches.
//! Instead, concatenate the already-clamped mesh groups in their original order,
//! recover (draw, original GroupID) in the mesh shader, and carry the draw row as
//! a non-interpolated primitive attribute to the pixel shader. No amplification
//! stage is needed: a plain mesh dispatch retires groups in x/y/z order.
//! https://microsoft.github.io/DirectX-Specs/d3d/MeshShader.html#rasterization-order
//!
//! This first ABI accepts only one-dimensional, already-budgeted records and a
//! combined x count below 64K. An incompatible batch retains ALL original
//! records through a separate indirect count; it is never truncated to fit.
//! The source is immutable through both consumers. Admission into a batch still
//! needs the existing recording boundaries plus a shader semantic proof: pixel
//! wave operations may see pixels from different original draws after fusion.

pub(crate) const MAX_RECORDS: u32 = 128;
pub(crate) const MAX_GROUPS: u32 = 65_535;
pub(crate) const PREFIX_AT: u32 = 64;
pub(crate) const BYTES: u32 = PREFIX_AT + MAX_RECORDS * 4;

/// Output: dispatch xyz, fused-record count, original-record count, row count,
/// reserved through byte 63, then the exclusive end group of each source row.
/// Inputs: source byte offset, row stride, root words, number of source rows.
/// The host must validate the complete input range before binding it. Only
/// clamped records enter here: this helper neither replaces nor recharges the
/// title-work budget. Nonempty non-linear shapes cause fallback; a zero in any
/// dimension preserves the original record's empty execution.
pub(crate) const PACK: &str = r#"
#define RS "RootConstants(num32BitConstants=4,b0), SRV(t0), UAV(u0)"
cbuffer Config : register(b0) { uint start; uint stride; uint words; uint rows; };
ByteAddressBuffer records : register(t0);
RWByteAddressBuffer output : register(u0);
[RootSignature(RS)] [numthreads(1,1,1)]
void main() {
    uint total = 0;
    bool valid = rows > 1 && rows <= 128 && words <= 64;
    for (uint i = 0; i < min(rows,128u); ++i) {
        uint3 count = records.Load3(start + i * stride + words * 4);
        // A disabled record stays disabled, regardless of its other axes.
        uint n = (count.x == 0 || count.y == 0 || count.z == 0) ? 0 : count.x;
        bool shape = n == 0 || (count.y == 1 && count.z == 1);
        bool fits = n <= 65535u - total;
        valid = valid && shape && fits;
        if (shape && fits) total += n;
        output.Store(64 + i * 4,total);
    }
    output.Store3(0,uint3(valid ? total : 0,1,1));
    output.Store(12,valid && total != 0 ? 1 : 0);
    output.Store(16,valid ? 0 : rows);
    output.Store(20,rows);
}
"#;

/// Return the CPU-validated source extent. A bad range must never reach PACK.
pub(crate) fn source_end(start: u64, stride: u32, words: u32, rows: u32, size: u64) -> Option<u32> {
    if !(1..=MAX_RECORDS).contains(&rows) || words > 64 || !stride.is_multiple_of(4) || !start.is_multiple_of(4) {
        return None;
    }
    let used = words.checked_mul(4)?.checked_add(12)?;
    if stride < used { return None; }
    let end = start.checked_add(u64::from(rows - 1) * u64::from(stride))?.checked_add(u64::from(used))?;
    if end > size { return None; }
    u32::try_from(end).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_bounds_reject_overflow_misalignment_and_partial_last_record() {
        assert_eq!(source_end(16,288,64,128,37_000),Some(36_860));
        assert_eq!(source_end(16,288,64,128,36_859),None);
        for (start,stride,words,rows,size) in [
            (1,288,64,2,1024), (0,287,64,2,1024), (0,256,64,2,1024),
            (0,288,65,2,1024), (0,288,64,0,1024), (0,288,64,129,100_000),
            (u64::MAX-3,288,64,2,u64::MAX), (u64::from(u32::MAX)-3,288,64,2,u64::MAX),
        ] { assert_eq!(source_end(start,stride,words,rows,size),None); }
    }
}

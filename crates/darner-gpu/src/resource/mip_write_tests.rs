//! Synthetic GPU-written mip checks through the real refresh/prelude path.
//! Based on the ordering fixture in lobomfz/VIctory-xmem 2039e43, with an
//! explicit software adapter, strict validation and no title/window required.

use super::*;
use crate::host::{Host, HostList};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS,
    DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1, IDXGIFactory4};

fn checked_host() -> &'static Host {
    assert!(crate::switch::on("DARNER_D3D12_WARP"));
    assert!(crate::switch::on("DARNER_D3D12_DEBUG") && crate::switch::on("DARNER_D3D12_ERROR_ABORT"));
    assert!(crate::texture::prelude_uploads());
    assert!(crate::texture::writes::on());
    let host = crate::host::host().expect("strict software host required");
    // SAFETY: read-only query of the actual adapter before recording work.
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
        let adapter: IDXGIAdapter1 = factory.EnumAdapterByLuid(host.device.GetAdapterLuid()).unwrap();
        assert_ne!(adapter.GetDesc1().unwrap().Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32, 0);
    }
    host
}

struct Title(This);
impl Drop for Title { fn drop(&mut self) { resource_release(self.0); } }

fn image() -> Title {
    array_image(1)
}

fn committed(desc: &ResourceDesc) -> Title {
    let properties = HeapProperties { kind: 1, cpu_pages: 0, pool: 0, creation_nodes: 0, visible_nodes: 0 };
    let mut made = std::ptr::null();
    assert_eq!(create_committed(std::ptr::null(), &properties, 0, desc, 0x400,
        std::ptr::null(), &RESOURCE_IIDS[0], &mut made), S_OK);
    Title(made)
}

fn array_image(layers: u16) -> Title {
    committed(&ResourceDesc {
        dimension: 3, alignment: 0, width: 8, height: 8, depth_or_array_size: layers,
        mip_levels: 2, format: 28, sample_count: 1, sample_quality: 0, layout: 0, flags: 0,
    })
}

fn fill(image: &Title, value: u8) {
    let (memory, desc) = texture_memory(image.0).unwrap();
    let bytes = footprint(&desc).unwrap().size as usize;
    // SAFETY: the synthetic resource owns this entire committed title allocation.
    unsafe { memory.cast_mut().write_bytes(value, bytes); }
}

fn finish(host: &Host, list: &HostList) {
    list.close();
    assert_eq!(host.log_messages(), None);
    host.execute(&[list]);
    assert_eq!(host.log_messages(), None);
}

fn read_level(host: &Host, image: &Title, level: u32) -> Vec<u8> {
    let list = host.new_list().unwrap();
    let (readback, side) = record_read(host, &list, image, level);
    finish(host, &list);
    read_bytes(&readback, side)
}

fn record_read(host: &Host, list: &HostList, image: &Title, level: u32) -> (ID3D12Resource, usize) {
    let texture = host_resource(image.0).unwrap();
    // SAFETY: a live retained texture, with the requested mip within its bounds.
    let desc = unsafe { texture.GetDesc() };
    assert!(level < u32::from(desc.MipLevels) * u32::from(desc.DepthOrArraySize));
    let side = (8usize >> (level % u32::from(desc.MipLevels))).max(1);
    let bytes = 256 * side;
    let readback = host.read_back_buffer(bytes as u64).unwrap();
    crate::list::ensure_state(list, image.0, 0x800);
    list.keep(&readback);
    // SAFETY: in-bounds copy into a live readback buffer. Both locations borrow
    // their resources, which remain alive through synchronous execution.
    unsafe {
        let from = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(texture), Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: level },
        };
        let to = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&readback), Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0, Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: desc.Format, Width: side as u32, Height: side as u32, Depth: 1, RowPitch: 256,
                },
            } },
        };
        list.list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
    }
    (readback, side)
}

fn read_bytes(readback: &ID3D12Resource, side: usize) -> Vec<u8> {
    let bytes = 256 * side;
    // SAFETY: GPU completion preceded this read; only the in-bounds texel bytes
    // of each row are returned, not uninitialised row padding.
    unsafe {
        let mut mapped = std::ptr::null_mut();
        readback.Map(0, None, Some(&mut mapped)).unwrap();
        let data = std::slice::from_raw_parts(mapped.cast::<u8>(), bytes);
        let out = (0..side).flat_map(|row| data[row*256..row*256+side*4].iter().copied()).collect();
        readback.Unmap(0, None);
        out
    }
}

fn copy_level(host: &Host, list: &HostList, image: &Title, level: u32, value: u8) {
    let texture = host_resource(image.0).unwrap();
    // SAFETY: a live texture queried to map an array subresource to its mip.
    let levels = u32::from(unsafe { texture.GetDesc() }.MipLevels);
    let side = (8u32 >> (level % levels)).max(1);
    let (source, data) = host.upload_buffer(u64::from(side) * 256).unwrap();
    crate::list::ensure_state(list, image.0, 0x400);
    list.keep(&source);
    // SAFETY: the new mapped allocation holds every source row; the open list
    // keeps it and the destination texture until the synchronous submission.
    unsafe {
        data.write_bytes(value, side as usize * 256);
        let to = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(texture), Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: level },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&source), Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0, Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: texture.GetDesc().Format, Width: side, Height: side, Depth: 1, RowPitch: 256,
                },
            } },
        };
        list.list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
    }
    crate::texture::writes::copied_into(list, image.0, Some(level));
}

#[test]
#[ignore = "owned strict WARP process, PRELUDE_UPLOADS=1, 30s deadline; no title data"]
fn an_earlier_upload_refreshes_only_levels_not_written_by_a_submitted_copy() {
    let host = checked_host();
    for levels in [&[0, 1][..], &[1][..]] {
        let image = image();
        fill(&image, 0x11);
        let texture = host_resource(image.0).unwrap();
        let zeros = host.new_list().unwrap();
        crate::list::ensure_state(&zeros, image.0, 0x400);
        crate::texture::zeros(&zeros, host, texture);
        finish(host, &zeros);

        // Record the upload first, but submit the GPU writer before it.
        let upload = host.new_list().unwrap();
        crate::texture::upload_from(&upload, image.0, 0);
        crate::list::ensure_state(&upload, image.0, 0x800);
        upload.close();
        let writer = host.new_list().unwrap();
        for &level in levels { copy_level(host, &writer, &image, level, 0xaa); }
        finish(host, &writer);
        fill(&image, 0x22);
        host.execute(&[&upload]);
        assert_eq!(host.log_messages(), None);
        let large = if levels.len() == 2 { 0xaa } else { 0x22 };
        assert_eq!(read_level(host, &image, 0), vec![large; 8*8*4], "large mip; copied {levels:?}");
        assert_eq!(read_level(host, &image, 1), vec![0xaa; 4*4*4], "small mip must retain GPU copy");
        if levels.len() == 1 {
            fill(&image, 0x33);
            let later = host.new_list().unwrap();
            crate::texture::upload_from(&later, image.0, 0);
            crate::list::ensure_state(&later, image.0, 0x800);
            finish(host, &later);
            assert_eq!(read_level(host, &image, 0), vec![0x33; 8*8*4]);
            assert_eq!(read_level(host, &image, 1), vec![0xaa; 4*4*4]);
        }
    }
}

#[test]
#[ignore = "same owned strict WARP process as the per-mip upload ordering fixture"]
fn an_upload_before_a_copy_in_its_own_list_still_runs_first() {
    let host = checked_host();
    let image = image();
    fill(&image, 0x44);
    let list = host.new_list().unwrap();
    crate::texture::upload_from(&list, image.0, 0);
    let (before, side) = record_read(host, &list, &image, 0);
    copy_level(host, &list, &image, 0, 0xaa);
    finish(host, &list);
    assert_eq!(read_bytes(&before, side), vec![0x44; 8*8*4], "read before copy needs CPU upload");
    assert_eq!(read_level(host, &image, 0), vec![0xaa; 8*8*4]);
    assert_eq!(read_level(host, &image, 1), vec![0x44; 4*4*4]);
}

#[test]
#[ignore = "same owned strict WARP process as the per-mip upload ordering fixture"]
fn an_abandoned_writer_does_not_suppress_the_next_upload() {
    let host = checked_host();
    let image = image();
    fill(&image, 0x55);
    {
        let discarded = host.new_list().unwrap();
        copy_level(host, &discarded, &image, 1, 0xaa);
        discarded.close();
    }
    let list = host.new_list().unwrap();
    crate::texture::upload_from(&list, image.0, 0);
    crate::list::ensure_state(&list, image.0, 0x800);
    finish(host, &list);
    assert_eq!(read_level(host, &image, 0), vec![0x55; 8*8*4]);
    assert_eq!(read_level(host, &image, 1), vec![0x55; 4*4*4]);
}

#[test]
#[ignore = "same owned strict WARP process as the per-mip upload ordering fixture"]
fn an_opaque_gpu_writer_keeps_the_whole_texture_protected() {
    let host = checked_host();
    let image = image();
    fill(&image, 0x66);
    let upload = host.new_list().unwrap();
    crate::texture::upload_from(&upload, image.0, 0);
    crate::list::ensure_state(&upload, image.0, 0x800);
    upload.close();
    let writer = host.new_list().unwrap();
    copy_level(host, &writer, &image, 0, 0xaa);
    copy_level(host, &writer, &image, 1, 0xbb);
    crate::texture::host_written(image.0); // An external pass or a zeroed GPU atlas.
    finish(host, &writer);
    host.execute(&[&upload]);
    assert_eq!(host.log_messages(), None);
    assert_eq!(read_level(host, &image, 0), vec![0xaa; 8*8*4]);
    assert_eq!(read_level(host, &image, 1), vec![0xbb; 4*4*4]);
}

#[test]
#[ignore = "same owned strict WARP process as the per-mip upload ordering fixture"]
fn an_array_copy_preserves_only_its_layer_and_mip() {
    let host = checked_host();
    let image = array_image(2);
    fill(&image, 0x22);
    let upload = host.new_list().unwrap();
    crate::texture::upload_from(&upload, image.0, 0);
    crate::list::ensure_state(&upload, image.0, 0x800);
    upload.close();
    let writer = host.new_list().unwrap();
    copy_level(host, &writer, &image, 3, 0xaa);
    finish(host, &writer);
    host.execute(&[&upload]);
    assert_eq!(host.log_messages(), None);
    for sub in 0..4 {
        let side = 8usize >> (sub % 2);
        let expected = if sub == 3 { 0xaa } else { 0x22 };
        assert_eq!(read_level(host, &image, sub), vec![expected; side*side*4], "subresource {sub}");
    }
}

#[test]
#[ignore = "owned strict WARP process with THIN=0; exercises the actual console copy entry point"]
fn the_console_copy_path_tracks_mips_and_protects_zeroed_atlases() {
    use crate::object::{guid, slot};
    let host = checked_host();
    assert_eq!(std::env::var("DARNER_THIN").as_deref(), Ok("0"));
    let null = std::ptr::null();
    let source = committed(&ResourceDesc {
        dimension: 1, alignment: 0, width: 2048, height: 1, depth_or_array_size: 1,
        mip_levels: 1, format: 0, sample_count: 1, sample_quality: 0, layout: 1, flags: 0,
    });
    let (data, _) = buffer_bytes(source.0).unwrap();
    // SAFETY: the source buffer owns all 2048 bytes.
    unsafe { data.write_bytes(0xaa, 2048); }
    let allocator_iid = guid(0x6102dee4, 0xaf59, 0x4b09, [0xb9,0x99,0xb4,0x4d,0x73,0xf0,0x9b,0x24]);
    let list_iid = guid(0x5b160d0f, 0xac1b, 0x4185, [0x8b,0xa8,0xb3,0xae,0x42,0xa5,0xa4,0x55]);
    for staged in [true, false] {
        let image = image();
        fill(&image, 0x22);
        let upload = host.new_list().unwrap();
        if staged { crate::texture::upload_from(&upload, image.0, 0); }
        crate::list::ensure_state(&upload, image.0, 0x800);
        upload.close();
        let (mut allocator, mut native) = (null, null);
        assert_eq!(crate::list::create_allocator(null, 0, &allocator_iid, &mut allocator), S_OK);
        assert_eq!(crate::list::create_list(null, 0, 0, allocator, null, &list_iid, &mut native), S_OK);
        #[repr(C)]
        struct Location { resource: This, kind: u32, footprint: PlacedFootprint }
        let rows = PlacedFootprint { offset: 0, format: 28, width: 4, height: 4, depth: 1, row_pitch: 256 };
        let from = Location { resource: source.0, kind: 1, footprint: rows };
        let to = Location { resource: image.0, kind: 0, footprint: PlacedFootprint { offset: 1, ..rows } };
        type Copy = extern "system" fn(This, *const Location, u32, u32, u32, *const Location, *const u8);
        slot::<Copy>(native, 0x80)(native, &to, 0, 0, 0, &from, null.cast());
        assert_eq!(slot::<extern "system" fn(This) -> HRESULT>(native, 0x48)(native), S_OK);
        host.execute(&[crate::list::host_list(native).unwrap()]);
        assert_eq!(host.log_messages(), None);
        host.execute(&[&upload]);
        let expected = if staged { 0x22 } else { 0 };
        assert_eq!(read_level(host, &image, 0), vec![expected; 8*8*4], "staged={staged}");
        assert_eq!(read_level(host, &image, 1), vec![0xaa; 4*4*4]);
        if !staged {
            let later = host.new_list().unwrap();
            crate::texture::upload_from(&later, image.0, 0);
            crate::list::ensure_state(&later, image.0, 0x800);
            finish(host, &later);
            assert_eq!(read_level(host, &image, 0), vec![0; 8*8*4], "atlas must not upload reused CPU bytes");
        }
        slot::<extern "system" fn(This) -> u32>(native, 0x10)(native);
        slot::<extern "system" fn(This) -> u32>(allocator, 0x10)(allocator);
    }
}

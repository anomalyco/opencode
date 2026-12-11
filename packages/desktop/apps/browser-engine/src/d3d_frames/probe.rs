//! Windows DXGI hardware adapter filtering (rejecting WARP/software adapters and mismatched LUIDs)
//! and shared NT texture/fence import capability probe for `d3d_frames`.

use windows::Win32::Foundation::{CloseHandle, GENERIC_ALL, LUID};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_FENCE_FLAG_SHARED,
    D3D11_RESOURCE_MISC_SHARED, D3D11_RESOURCE_MISC_SHARED_NTHANDLE, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, ID3D11Device1, ID3D11Device5, ID3D11Fence, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_DESC1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_SHARED_RESOURCE_READ,
    DXGI_SHARED_RESOURCE_WRITE, IDXGIAdapter, IDXGIAdapter1, IDXGIFactory4, IDXGIResource1,
};
use windows::core::{Interface, PCWSTR};

/// Microsoft Basic Render Driver (WARP) PCI IDs (also catches headless non-software WARP).
const WARP_VENDOR_ID: u32 = 0x1414;
const WARP_DEVICE_ID: u32 = 0x008C;

fn is_hardware_dxgi_adapter(desc: &DXGI_ADAPTER_DESC1) -> bool {
    let sw = (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0;
    !sw && !(desc.VendorId == WARP_VENDOR_ID && desc.DeviceId == WARP_DEVICE_ID)
}

/// Resolves the hardware DXGI adapter matching `luid` (or the first hardware adapter when `None`).
/// Returns `None` on WARP/software adapters, missing/incompatible LUIDs, or absent hardware GPUs
/// so the engine starts directly in CPU frame mode instead of opening an unusable D3D ring.
pub(super) fn select_hardware_adapter(luid: Option<(i32, u32)>) -> Option<IDXGIAdapter> {
    let factory: IDXGIFactory4 = unsafe { CreateDXGIFactory1() }.ok()?;
    let adapter1: IDXGIAdapter1 = match luid {
        Some((high, low)) => {
            let a: IDXGIAdapter1 =
                unsafe { factory.EnumAdapterByLuid(LUID { LowPart: low, HighPart: high }) }.ok()?;
            let desc = unsafe { a.GetDesc1() }.ok()?;
            if !is_hardware_dxgi_adapter(&desc) {
                eprintln!(
                    "browser engine: D3D11 adapter luid=({high},{low}) is WARP/software; using CPU frames"
                );
                return None;
            }
            a
        }
        None => (0u32..)
            .map_while(|i| unsafe { factory.EnumAdapters1(i) }.ok())
            .find(|a| unsafe { a.GetDesc1() }.is_ok_and(|d| is_hardware_dxgi_adapter(&d)))?,
    };
    adapter1.cast::<IDXGIAdapter>().ok()
}

/// Verifies that `device` supports shared NT BGRA textures, `ID3D11Device1::OpenSharedResource1`,
/// and shared `ID3D11Fence` handles before committing tabs to `shared_texture_enabled = 1`.
pub(super) fn probe_shared_import(device: &ID3D11Device5) -> Option<()> {
    let dev1: ID3D11Device1 = device.cast().ok()?;
    let desc = D3D11_TEXTURE2D_DESC {
        Width: 16,
        Height: 16,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: (D3D11_RESOURCE_MISC_SHARED.0 | D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0) as u32,
    };
    let mut tex: Option<ID3D11Texture2D> = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut tex)) }.ok()?;
    let tex: ID3D11Texture2D = tex?;
    let tex_resource: IDXGIResource1 = tex.cast().ok()?;
    let tex_handle = unsafe {
        tex_resource.CreateSharedHandle(
            None,
            DXGI_SHARED_RESOURCE_READ.0 | DXGI_SHARED_RESOURCE_WRITE.0,
            PCWSTR::null(),
        )
    }
    .ok()?;
    let opened: Result<ID3D11Texture2D, _> =
        unsafe { dev1.OpenSharedResource1::<ID3D11Texture2D>(tex_handle) };
    unsafe {
        let _ = CloseHandle(tex_handle);
    }
    opened.ok()?;

    let mut fence: Option<ID3D11Fence> = None;
    unsafe { device.CreateFence(0, D3D11_FENCE_FLAG_SHARED, &mut fence) }.ok()?;
    let fence: ID3D11Fence = fence?;
    let fence_handle =
        unsafe { fence.CreateSharedHandle(None, GENERIC_ALL.0, PCWSTR::null()) }.ok()?;
    unsafe {
        let _ = CloseHandle(fence_handle);
    }
    Some(())
}

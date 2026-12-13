/* Compile-only check (`-fsyntax-only`) run by build.rs when the receiver is
 * built for Windows: the COM method slots and struct layouts that src/d3d.rs
 * and src/win.rs write by hand must match mingw-w64's own headers. A wrong
 * slot would call another method of the interface, so the build fails
 * instead. Keep the numbers in step with the constants in src/d3d.rs. */
#define COBJMACROS
#include <stddef.h>
#include <windows.h>
#include <d3d11.h>

#define SLOT(vtbl, method) (offsetof(vtbl, method) / sizeof(void *))

_Static_assert(SLOT(ID3D11DeviceVtbl, Release) == 2, "IUnknown::Release");
_Static_assert(SLOT(ID3D11DeviceVtbl, CreateTexture2D) == 5, "CreateTexture2D");
_Static_assert(SLOT(ID3D11DeviceVtbl, OpenSharedResource) == 28, "OpenSharedResource");
_Static_assert(SLOT(ID3D11DeviceVtbl, GetFeatureLevel) == 37, "GetFeatureLevel");
_Static_assert(SLOT(ID3D11DeviceContextVtbl, Map) == 14, "Map");
_Static_assert(SLOT(ID3D11DeviceContextVtbl, Unmap) == 15, "Unmap");
_Static_assert(SLOT(ID3D11DeviceContextVtbl, CopyResource) == 47, "CopyResource");
_Static_assert(SLOT(ID3D11DeviceContextVtbl, Flush) == 111, "Flush");
_Static_assert(SLOT(ID3D11Texture2DVtbl, GetDesc) == 10, "GetDesc");

_Static_assert(sizeof(D3D11_TEXTURE2D_DESC) == 44, "D3D11_TEXTURE2D_DESC");
_Static_assert(offsetof(D3D11_TEXTURE2D_DESC, Format) == 16, "desc.Format");
_Static_assert(offsetof(D3D11_TEXTURE2D_DESC, Usage) == 28, "desc.Usage");
_Static_assert(sizeof(D3D11_MAPPED_SUBRESOURCE) == 16, "D3D11_MAPPED_SUBRESOURCE");
_Static_assert(offsetof(D3D11_MAPPED_SUBRESOURCE, RowPitch) == 8, "RowPitch");
_Static_assert(sizeof(MEMORY_BASIC_INFORMATION) == 48, "MEMORY_BASIC_INFORMATION");
_Static_assert(offsetof(MEMORY_BASIC_INFORMATION, RegionSize) == 24, "RegionSize");

_Static_assert(D3D11_USAGE_STAGING == 3, "D3D11_USAGE_STAGING");
_Static_assert(D3D11_CPU_ACCESS_READ == 0x20000, "D3D11_CPU_ACCESS_READ");
_Static_assert(D3D11_MAP_READ == 1, "D3D11_MAP_READ");
_Static_assert(D3D11_CREATE_DEVICE_BGRA_SUPPORT == 0x20, "BGRA_SUPPORT");
_Static_assert(D3D_DRIVER_TYPE_HARDWARE == 1, "DRIVER_TYPE_HARDWARE");
_Static_assert(D3D11_SDK_VERSION == 7, "D3D11_SDK_VERSION");
_Static_assert(FILE_MAP_READ == 4, "FILE_MAP_READ");

/* The ring slots: files the bridge created in /dev/shm, opened read-write. */
_Static_assert(FILE_MAP_WRITE == 2, "FILE_MAP_WRITE");
_Static_assert(GENERIC_READ == 0x80000000u, "GENERIC_READ");
_Static_assert(GENERIC_WRITE == 0x40000000, "GENERIC_WRITE");
_Static_assert(FILE_SHARE_READ == 1 && FILE_SHARE_WRITE == 2, "FILE_SHARE_*");
_Static_assert(OPEN_EXISTING == 3, "OPEN_EXISTING");
_Static_assert(FILE_ATTRIBUTE_NORMAL == 0x80, "FILE_ATTRIBUTE_NORMAL");
_Static_assert(PAGE_READWRITE == 4, "PAGE_READWRITE");

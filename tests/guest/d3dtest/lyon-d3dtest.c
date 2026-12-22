/* lyon-d3dtest: checks Direct3D 11 and 12 in a lyon-vgpu guest.
 *
 * For each API, on the adapter DXGI lists first:
 *   - the adapter and the device (feature level, D3D12 capabilities);
 *   - drawing: a gradient into a 256x256 texture, read back and compared
 *     pixel by pixel with what it must be;
 *   - compute: a shader writes 1M integers, all read back and checked;
 *   - presenting: a window with a flip-model swapchain, 4096 animated quads,
 *     4 s at vsync, with the frame rate and the spread of frame times;
 *   - throughput: the same scene drawn offscreen as fast as it goes.
 * Results go to the file named on the command line (default
 * C:\lyon\d3dtest.txt). Exit code: the number of failed checks.
 *
 * Built on the host without a C runtime: scripts/build-guest-tests.sh (clang,
 * lld-link, headers generated from Wine's IDL). */

#define COBJMACROS
#define WIDL_C_INLINE_WRAPPERS
#define WIN32_LEAN_AND_MEAN
#include <initguid.h>
#include <windows.h>
#include <dxgi1_4.h>
#include <d3d11.h>
#include <d3d12.h>
#include <d3dcompiler.h>

#include "../common/lyon-test.h"

/* ---- shaders ------------------------------------------------------- */

static const char hlsl[] =
"cbuffer C : register(b0) { float t; float aspect; float2 pad; };\n"
"struct V { float4 pos : SV_Position; float3 col : COLOR; };\n"
/* the check: a full-screen triangle, a gradient by pixel position */
"V vs_full(uint id : SV_VertexID) {\n"
"  V o; float2 uv = float2((id << 1) & 2, id & 2);\n"
"  o.pos = float4(uv * float2(2, -2) + float2(-1, 1), 0, 1); o.col = 0; return o; }\n"
"float4 ps_full(V i) : SV_Target { return float4(i.pos.x / 256.0, i.pos.y / 256.0, 0.5, 1); }\n"
/* the scene: 64x64 spinning quads with some arithmetic per pixel */
"V vs_scene(uint id : SV_VertexID, uint inst : SV_InstanceID) {\n"
"  static const float2 c[6] = { {-1,-1}, {1,-1}, {-1,1}, {-1,1}, {1,-1}, {1,1} };\n"
"  float2 cell = float2(inst % 64, inst / 64);\n"
"  float a = t * 2.0 + (cell.x + cell.y) * 0.15; float s, k; sincos(a, s, k);\n"
"  float2 p = c[id] * 0.012; p = float2(p.x * k - p.y * s, p.x * s + p.y * k);\n"
"  float2 at = (cell + 0.5) / 64.0 * 2.0 - 1.0;\n"
"  V o; o.pos = float4(at.x + p.x / aspect, at.y + p.y, 0, 1);\n"
"  o.col = 0.5 + 0.5 * float3(sin(a), sin(a + 2.1), sin(a + 4.2)); return o; }\n"
"float4 ps_scene(V i) : SV_Target {\n"
"  float3 c = i.col; [loop] for (int k = 0; k < 24; k++) c = frac(c * 1.0013 + sin(c.yzx * 3.1 + k) * 0.01);\n"
"  return float4(c, 1); }\n"
"RWStructuredBuffer<uint> u : register(u0);\n"
"[numthreads(64, 1, 1)] void cs(uint3 id : SV_DispatchThreadID) { u[id.x] = id.x * id.x + 7u; }\n";

static ID3DBlob *compile(const char *entry, const char *target)
{
    ID3DBlob *code = NULL, *err = NULL;
    HRESULT hr = D3DCompile(hlsl, sizeof(hlsl) - 1, "lyon-d3dtest.hlsl", NULL, NULL, entry, target,
                            D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, &code, &err);
    if (FAILED(hr)) {
        say("FAIL compiling %s (%s): 0x%08x %s", entry, target, (unsigned)hr,
            err ? (const char *)ID3D10Blob_GetBufferPointer(err) : "");
        failures++;
    }
    if (err) ID3D10Blob_Release(err);
    return code;
}

struct consts { float t, aspect, pad[2]; };

#define PRESENT_SECS 4.0
#define OFFSCREEN_FRAMES 3000

/* ---- Direct3D 11 ---------------------------------------------------- */

static void test_d3d11(IDXGIAdapter1 *adapter, IDXGIFactory2 *factory)
{
    char a[32];
    ID3D11Device *dev = NULL;
    ID3D11DeviceContext *ctx = NULL;
    D3D_FEATURE_LEVEL levels[] = { D3D_FEATURE_LEVEL_12_1, D3D_FEATURE_LEVEL_12_0, D3D_FEATURE_LEVEL_11_1,
                                   D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_10_0 };
    D3D_FEATURE_LEVEL got;
    HRESULT hr = D3D11CreateDevice((IDXGIAdapter *)adapter, D3D_DRIVER_TYPE_UNKNOWN, NULL, 0, levels,
                                   ARRAYSIZE(levels), D3D11_SDK_VERSION, &dev, &got, &ctx);
    check(SUCCEEDED(hr), "D3D11 device on the adapter");
    if (FAILED(hr)) { say("INFO D3D11CreateDevice: 0x%08x", (unsigned)hr); return; }
    say("INFO D3D11 feature level %d_%d", (got >> 12) & 0xf, (got >> 8) & 0xf);
    check(got >= D3D_FEATURE_LEVEL_11_0, "D3D11 feature level 11_0 or higher");

    ID3DBlob *vsf = compile("vs_full", "vs_5_0"), *psf = compile("ps_full", "ps_5_0");
    ID3DBlob *vss = compile("vs_scene", "vs_5_0"), *pss = compile("ps_scene", "ps_5_0");
    ID3DBlob *csb = compile("cs", "cs_5_0");
    if (!vsf || !psf || !vss || !pss || !csb) return;
    ID3D11VertexShader *vs_full, *vs_scene;
    ID3D11PixelShader *ps_full, *ps_scene;
    ID3D11ComputeShader *cs;
    ID3D11Device_CreateVertexShader(dev, ID3D10Blob_GetBufferPointer(vsf), ID3D10Blob_GetBufferSize(vsf), NULL, &vs_full);
    ID3D11Device_CreatePixelShader(dev, ID3D10Blob_GetBufferPointer(psf), ID3D10Blob_GetBufferSize(psf), NULL, &ps_full);
    ID3D11Device_CreateVertexShader(dev, ID3D10Blob_GetBufferPointer(vss), ID3D10Blob_GetBufferSize(vss), NULL, &vs_scene);
    ID3D11Device_CreatePixelShader(dev, ID3D10Blob_GetBufferPointer(pss), ID3D10Blob_GetBufferSize(pss), NULL, &ps_scene);
    hr = ID3D11Device_CreateComputeShader(dev, ID3D10Blob_GetBufferPointer(csb), ID3D10Blob_GetBufferSize(csb), NULL, &cs);
    check(SUCCEEDED(hr), "D3D11 shaders created");

    /* drawing, checked */
    D3D11_TEXTURE2D_DESC td;
    ZERO(td);
    td.Width = td.Height = TEX; td.MipLevels = td.ArraySize = 1; td.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
    td.SampleDesc.Count = 1; td.Usage = D3D11_USAGE_DEFAULT; td.BindFlags = D3D11_BIND_RENDER_TARGET;
    ID3D11Texture2D *rt, *staging;
    ID3D11RenderTargetView *rtv;
    ID3D11Device_CreateTexture2D(dev, &td, NULL, &rt);
    ID3D11Device_CreateRenderTargetView(dev, (ID3D11Resource *)rt, NULL, &rtv);
    td.Usage = D3D11_USAGE_STAGING; td.BindFlags = 0; td.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
    ID3D11Device_CreateTexture2D(dev, &td, NULL, &staging);
    D3D11_VIEWPORT vp = { 0, 0, TEX, TEX, 0, 1 };
    float black[4] = { 0, 0, 0, 0 };
    /* No culling, as in the D3D12 pipeline: the scene's quads wind
     * counter-clockwise, which the default state culls. */
    D3D11_RASTERIZER_DESC rd;
    ZERO(rd);
    rd.FillMode = D3D11_FILL_SOLID; rd.CullMode = D3D11_CULL_NONE; rd.DepthClipEnable = TRUE;
    ID3D11RasterizerState *rs = NULL;
    ID3D11Device_CreateRasterizerState(dev, &rd, &rs);
    ID3D11DeviceContext_RSSetState(ctx, rs);
    ID3D11DeviceContext_ClearRenderTargetView(ctx, rtv, black);
    ID3D11DeviceContext_OMSetRenderTargets(ctx, 1, &rtv, NULL);
    ID3D11DeviceContext_RSSetViewports(ctx, 1, &vp);
    ID3D11DeviceContext_IASetPrimitiveTopology(ctx, D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
    ID3D11DeviceContext_VSSetShader(ctx, vs_full, NULL, 0);
    ID3D11DeviceContext_PSSetShader(ctx, ps_full, NULL, 0);
    ID3D11DeviceContext_Draw(ctx, 3, 0);
    ID3D11DeviceContext_CopyResource(ctx, (ID3D11Resource *)staging, (ID3D11Resource *)rt);
    D3D11_MAPPED_SUBRESOURCE map;
    hr = ID3D11DeviceContext_Map(ctx, (ID3D11Resource *)staging, 0, D3D11_MAP_READ, 0, &map);
    if (SUCCEEDED(hr)) {
        int bad = check_gradient(map.pData, map.RowPitch);
        ID3D11DeviceContext_Unmap(ctx, (ID3D11Resource *)staging, 0);
        check(bad == 0, "D3D11 drawing: every pixel of the gradient right");
    } else check(0, "D3D11 drawing: reading the texture back");

    /* compute, checked */
    D3D11_BUFFER_DESC bd;
    ZERO(bd);
    bd.ByteWidth = CS_N * 4; bd.Usage = D3D11_USAGE_DEFAULT; bd.BindFlags = D3D11_BIND_UNORDERED_ACCESS;
    bd.MiscFlags = D3D11_RESOURCE_MISC_BUFFER_STRUCTURED; bd.StructureByteStride = 4;
    ID3D11Buffer *ub, *ustage;
    ID3D11UnorderedAccessView *uav;
    ID3D11Device_CreateBuffer(dev, &bd, NULL, &ub);
    ID3D11Device_CreateUnorderedAccessView(dev, (ID3D11Resource *)ub, NULL, &uav);
    bd.Usage = D3D11_USAGE_STAGING; bd.BindFlags = 0; bd.CPUAccessFlags = D3D11_CPU_ACCESS_READ; bd.MiscFlags = 0;
    ID3D11Device_CreateBuffer(dev, &bd, NULL, &ustage);
    ID3D11DeviceContext_CSSetShader(ctx, cs, NULL, 0);
    ID3D11DeviceContext_CSSetUnorderedAccessViews(ctx, 0, 1, &uav, NULL);
    ID3D11DeviceContext_Dispatch(ctx, CS_N / 64, 1, 1);
    ID3D11DeviceContext_CopyResource(ctx, (ID3D11Resource *)ustage, (ID3D11Resource *)ub);
    hr = ID3D11DeviceContext_Map(ctx, (ID3D11Resource *)ustage, 0, D3D11_MAP_READ, 0, &map);
    if (SUCCEEDED(hr)) {
        int bad = check_squares(map.pData);
        ID3D11DeviceContext_Unmap(ctx, (ID3D11Resource *)ustage, 0);
        check(bad == 0, "D3D11 compute: all 1048576 results right");
    } else check(0, "D3D11 compute: reading the buffer back");

    /* timestamps around a known compute job, against the wall time */
    {
        D3D11_QUERY_DESC qd = { D3D11_QUERY_TIMESTAMP_DISJOINT, 0 };
        ID3D11Query *disjoint = NULL, *ts0 = NULL, *ts1 = NULL;
        ID3D11Device_CreateQuery(dev, &qd, &disjoint);
        qd.Query = D3D11_QUERY_TIMESTAMP;
        ID3D11Device_CreateQuery(dev, &qd, &ts0);
        ID3D11Device_CreateQuery(dev, &qd, &ts1);
        check(disjoint && ts0 && ts1, "D3D11 timestamp queries");
        if (disjoint && ts0 && ts1) {
            double t0 = now_ms();
            ID3D11DeviceContext_Begin(ctx, (ID3D11Asynchronous *)disjoint);
            ID3D11DeviceContext_End(ctx, (ID3D11Asynchronous *)ts0);
            for (int i = 0; i < 400; i++) ID3D11DeviceContext_Dispatch(ctx, CS_N / 64, 1, 1);
            ID3D11DeviceContext_End(ctx, (ID3D11Asynchronous *)ts1);
            ID3D11DeviceContext_End(ctx, (ID3D11Asynchronous *)disjoint);
            D3D11_QUERY_DATA_TIMESTAMP_DISJOINT dj;
            ZERO(dj);
            while (ID3D11DeviceContext_GetData(ctx, (ID3D11Asynchronous *)disjoint, &dj, sizeof(dj), 0) == S_FALSE) Sleep(0);
            double wall = now_ms() - t0;
            UINT64 a0 = 0, a1 = 0;
            ID3D11DeviceContext_GetData(ctx, (ID3D11Asynchronous *)ts0, &a0, sizeof(a0), 0);
            ID3D11DeviceContext_GetData(ctx, (ID3D11Asynchronous *)ts1, &a1, sizeof(a1), 0);
            double gpu = dj.Frequency ? (double)(a1 - a0) * 1000.0 / (double)dj.Frequency : 0;
            char a[32], b[32], c[32], e[32];
            say("INFO D3D11 timestamp frequency %s MHz; 400 dispatches of 1M threads: %s ms by GPU timestamps, %s ms wall (%s x)",
                fmt2(dj.Frequency / 1e6, a), fmt2(gpu, b), fmt2(wall, c), fmt2(wall > 0 ? gpu / wall : 0, e));
            check(!dj.Disjoint && gpu > 0 && gpu <= wall * 1.02 + 0.5, "D3D11 timestamps time a job within its wall time");
        }
        if (disjoint) ID3D11Query_Release(disjoint);
        if (ts0) ID3D11Query_Release(ts0);
        if (ts1) ID3D11Query_Release(ts1);
    }

    /* the scene's constants */
    D3D11_BUFFER_DESC cbd;
    ZERO(cbd);
    cbd.ByteWidth = sizeof(struct consts); cbd.Usage = D3D11_USAGE_DEFAULT; cbd.BindFlags = D3D11_BIND_CONSTANT_BUFFER;
    ID3D11Buffer *cb;
    ID3D11Device_CreateBuffer(dev, &cbd, NULL, &cb);
    struct consts k = { 0, 1280.0f / 720.0f, { 0, 0 } };

    /* the scene once, into the 256x256 texture, checked */
    {
        struct consts k1 = { 0.25f, 1.0f, { 0, 0 } };
        ID3D11DeviceContext_UpdateSubresource(ctx, (ID3D11Resource *)cb, 0, NULL, &k1, 0, 0);
        ID3D11DeviceContext_ClearRenderTargetView(ctx, rtv, black);
        ID3D11DeviceContext_OMSetRenderTargets(ctx, 1, &rtv, NULL);
        ID3D11DeviceContext_RSSetViewports(ctx, 1, &vp);
        ID3D11DeviceContext_VSSetShader(ctx, vs_scene, NULL, 0);
        ID3D11DeviceContext_VSSetConstantBuffers(ctx, 0, 1, &cb);
        ID3D11DeviceContext_PSSetShader(ctx, ps_scene, NULL, 0);
        ID3D11DeviceContext_DrawInstanced(ctx, 6, 4096, 0, 0);
        ID3D11DeviceContext_CopyResource(ctx, (ID3D11Resource *)staging, (ID3D11Resource *)rt);
        int coloured = 0;
        if (SUCCEEDED(ID3D11DeviceContext_Map(ctx, (ID3D11Resource *)staging, 0, D3D11_MAP_READ, 0, &map))) {
            coloured = scene_drawn(map.pData, map.RowPitch, 0);
            ID3D11DeviceContext_Unmap(ctx, (ID3D11Resource *)staging, 0);
        }
        check(coloured > 1000, "D3D11 instanced scene drawn (4096 quads)");
    }

    /* presenting */
    HWND win = make_window("lyon-d3dtest: Direct3D 11");
    DXGI_SWAP_CHAIN_DESC1 sd;
    ZERO(sd);
    sd.Width = 1280; sd.Height = 720; sd.Format = DXGI_FORMAT_B8G8R8A8_UNORM; sd.SampleDesc.Count = 1;
    sd.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT; sd.BufferCount = 2; sd.SwapEffect = DXGI_SWAP_EFFECT_FLIP_DISCARD;
    IDXGISwapChain1 *sc = NULL;
    hr = IDXGIFactory2_CreateSwapChainForHwnd(factory, (IUnknown *)dev, win, &sd, NULL, NULL, &sc);
    check(SUCCEEDED(hr), "D3D11 flip-model swapchain");
    if (SUCCEEDED(hr)) {
        ID3D11Texture2D *bb;
        ID3D11RenderTargetView *bbv;
        IDXGISwapChain1_GetBuffer(sc, 0, &IID_ID3D11Texture2D, (void **)&bb);
        ID3D11Device_CreateRenderTargetView(dev, (ID3D11Resource *)bb, NULL, &bbv);
        D3D11_VIEWPORT wvp = { 0, 0, 1280, 720, 0, 1 };
        float bg[4] = { 0.05f, 0.05f, 0.1f, 1 };
        double start = now_ms();
        int n = 0, present_fail = 0;
        while (now_ms() - start < PRESENT_SECS * 1000 && n < MAX_FRAMES) {
            pump();
            k.t = (float)((now_ms() - start) / 1000.0);
            ID3D11DeviceContext_UpdateSubresource(ctx, (ID3D11Resource *)cb, 0, NULL, &k, 0, 0);
            ID3D11DeviceContext_OMSetRenderTargets(ctx, 1, &bbv, NULL);
            ID3D11DeviceContext_RSSetViewports(ctx, 1, &wvp);
            ID3D11DeviceContext_ClearRenderTargetView(ctx, bbv, bg);
            ID3D11DeviceContext_VSSetShader(ctx, vs_scene, NULL, 0);
            ID3D11DeviceContext_VSSetConstantBuffers(ctx, 0, 1, &cb);
            ID3D11DeviceContext_PSSetShader(ctx, ps_scene, NULL, 0);
            ID3D11DeviceContext_DrawInstanced(ctx, 6, 4096, 0, 0);
            if (FAILED(IDXGISwapChain1_Present(sc, 1, 0))) present_fail++;
            frame_at[n++] = now_ms();
        }
        double secs = (frame_at[n - 1] - start) / 1000.0;
        check(present_fail == 0, "D3D11 every Present succeeded");
        report_frames("D3D11", n, secs);
        ID3D11RenderTargetView_Release(bbv);
        ID3D11Texture2D_Release(bb);
        IDXGISwapChain1_Release(sc);
    }
    DestroyWindow(win);
    pump();

    /* throughput */
    td.Width = 1280; td.Height = 720; td.Usage = D3D11_USAGE_DEFAULT; td.BindFlags = D3D11_BIND_RENDER_TARGET;
    td.CPUAccessFlags = 0;
    ID3D11Texture2D *off;
    ID3D11RenderTargetView *offv;
    ID3D11Device_CreateTexture2D(dev, &td, NULL, &off);
    ID3D11Device_CreateRenderTargetView(dev, (ID3D11Resource *)off, NULL, &offv);
    D3D11_VIEWPORT ovp = { 0, 0, 1280, 720, 0, 1 };
    double t0 = now_ms();
    for (int i = 0; i < OFFSCREEN_FRAMES; i++) {
        k.t = i / 120.0f;
        ID3D11DeviceContext_UpdateSubresource(ctx, (ID3D11Resource *)cb, 0, NULL, &k, 0, 0);
        ID3D11DeviceContext_OMSetRenderTargets(ctx, 1, &offv, NULL);
        ID3D11DeviceContext_RSSetViewports(ctx, 1, &ovp);
        ID3D11DeviceContext_ClearRenderTargetView(ctx, offv, black);
        ID3D11DeviceContext_DrawInstanced(ctx, 6, 4096, 0, 0);
        if (i % 60 == 59) ID3D11DeviceContext_Flush(ctx);
    }
    /* wait for the GPU: a copy read back */
    D3D11_BOX corner = { 0, 0, 0, TEX, TEX, 1 };
    ID3D11DeviceContext_CopySubresourceRegion(ctx, (ID3D11Resource *)staging, 0, 0, 0, 0, (ID3D11Resource *)off, 0, &corner);
    int coloured = 0;
    if (SUCCEEDED(ID3D11DeviceContext_Map(ctx, (ID3D11Resource *)staging, 0, D3D11_MAP_READ, 0, &map))) {
        coloured = scene_drawn(map.pData, map.RowPitch, 0);
        ID3D11DeviceContext_Unmap(ctx, (ID3D11Resource *)staging, 0);
    }
    check(coloured > 1000, "D3D11 offscreen frames drawn (quads in the read-back corner)");
    say("INFO D3D11 offscreen: %s frames/s (1280x720, %d frames of 4096 quads)", fmt2(OFFSCREEN_FRAMES * 1000.0 / (now_ms() - t0), a), OFFSCREEN_FRAMES);
    ID3D11DeviceContext_Release(ctx);
    ID3D11Device_Release(dev);
}

/* ---- Direct3D 12 ---------------------------------------------------- */

struct d12 {
    ID3D12Device *dev;
    ID3D12CommandQueue *q;
    ID3D12CommandAllocator *alloc[3];
    ID3D12GraphicsCommandList *list;
    ID3D12Fence *fence;
    UINT64 value;
    HANDLE event;
};

static void d12_wait(struct d12 *d)
{
    UINT64 v = ++d->value;
    ID3D12CommandQueue_Signal(d->q, d->fence, v);
    if (ID3D12Fence_GetCompletedValue(d->fence) < v) {
        ID3D12Fence_SetEventOnCompletion(d->fence, v, d->event);
        WaitForSingleObject(d->event, 10000);
    }
}

static void d12_submit(struct d12 *d)
{
    ID3D12GraphicsCommandList_Close(d->list);
    ID3D12CommandQueue_ExecuteCommandLists(d->q, 1, (ID3D12CommandList **)&d->list);
}

static void barrier(ID3D12GraphicsCommandList *l, ID3D12Resource *r, D3D12_RESOURCE_STATES from, D3D12_RESOURCE_STATES to)
{
    D3D12_RESOURCE_BARRIER b;
    ZERO(b);
    b.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
    b.Transition.pResource = r;
    b.Transition.Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
    b.Transition.StateBefore = from;
    b.Transition.StateAfter = to;
    ID3D12GraphicsCommandList_ResourceBarrier(l, 1, &b);
}

static ID3D12Resource *d12_buffer(ID3D12Device *dev, D3D12_HEAP_TYPE heap, UINT64 size, D3D12_RESOURCE_FLAGS flags,
                                  D3D12_RESOURCE_STATES state)
{
    D3D12_HEAP_PROPERTIES hp;
    ZERO(hp);
    hp.Type = heap;
    D3D12_RESOURCE_DESC rd;
    ZERO(rd);
    rd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER; rd.Width = size; rd.Height = 1; rd.DepthOrArraySize = 1;
    rd.MipLevels = 1; rd.SampleDesc.Count = 1; rd.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR; rd.Flags = flags;
    ID3D12Resource *r = NULL;
    ID3D12Device_CreateCommittedResource(dev, &hp, D3D12_HEAP_FLAG_NONE, &rd, state, NULL, &IID_ID3D12Resource, (void **)&r);
    return r;
}

static ID3D12Resource *d12_target(ID3D12Device *dev, UINT w, UINT h, DXGI_FORMAT f)
{
    D3D12_HEAP_PROPERTIES hp;
    ZERO(hp);
    hp.Type = D3D12_HEAP_TYPE_DEFAULT;
    D3D12_RESOURCE_DESC rd;
    ZERO(rd);
    rd.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D; rd.Width = w; rd.Height = h; rd.DepthOrArraySize = 1;
    rd.MipLevels = 1; rd.Format = f; rd.SampleDesc.Count = 1; rd.Flags = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
    D3D12_CLEAR_VALUE cv;
    ZERO(cv);
    cv.Format = f;
    ID3D12Resource *r = NULL;
    ID3D12Device_CreateCommittedResource(dev, &hp, D3D12_HEAP_FLAG_NONE, &rd, D3D12_RESOURCE_STATE_RENDER_TARGET, &cv,
                                         &IID_ID3D12Resource, (void **)&r);
    return r;
}

static ID3D12RootSignature *root_signature(ID3D12Device *dev, int compute)
{
    D3D12_ROOT_PARAMETER p;
    ZERO(p);
    if (compute) {
        p.ParameterType = D3D12_ROOT_PARAMETER_TYPE_UAV;
        p.ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
    } else {
        p.ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
        p.Constants.Num32BitValues = 4;
        p.ShaderVisibility = D3D12_SHADER_VISIBILITY_VERTEX;
    }
    D3D12_ROOT_SIGNATURE_DESC rs;
    ZERO(rs);
    rs.NumParameters = 1; rs.pParameters = &p;
    ID3DBlob *blob = NULL, *err = NULL;
    ID3D12RootSignature *sig = NULL;
    if (SUCCEEDED(D3D12SerializeRootSignature(&rs, D3D_ROOT_SIGNATURE_VERSION_1, &blob, &err))) {
        ID3D12Device_CreateRootSignature(dev, 0, ID3D10Blob_GetBufferPointer(blob), ID3D10Blob_GetBufferSize(blob),
                                         &IID_ID3D12RootSignature, (void **)&sig);
        ID3D10Blob_Release(blob);
    }
    if (err) ID3D10Blob_Release(err);
    return sig;
}

static ID3D12PipelineState *graphics_pso(ID3D12Device *dev, ID3D12RootSignature *sig, ID3DBlob *vs, ID3DBlob *ps,
                                         DXGI_FORMAT f)
{
    D3D12_GRAPHICS_PIPELINE_STATE_DESC d;
    ZERO(d);
    d.pRootSignature = sig;
    d.VS.pShaderBytecode = ID3D10Blob_GetBufferPointer(vs); d.VS.BytecodeLength = ID3D10Blob_GetBufferSize(vs);
    d.PS.pShaderBytecode = ID3D10Blob_GetBufferPointer(ps); d.PS.BytecodeLength = ID3D10Blob_GetBufferSize(ps);
    d.BlendState.RenderTarget[0].RenderTargetWriteMask = D3D12_COLOR_WRITE_ENABLE_ALL;
    d.SampleMask = 0xffffffff;
    d.RasterizerState.FillMode = D3D12_FILL_MODE_SOLID;
    d.RasterizerState.CullMode = D3D12_CULL_MODE_NONE;
    d.RasterizerState.DepthClipEnable = TRUE;
    d.PrimitiveTopologyType = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
    d.NumRenderTargets = 1; d.RTVFormats[0] = f; d.SampleDesc.Count = 1;
    ID3D12PipelineState *pso = NULL;
    HRESULT hr = ID3D12Device_CreateGraphicsPipelineState(dev, &d, &IID_ID3D12PipelineState, (void **)&pso);
    if (FAILED(hr)) say("INFO CreateGraphicsPipelineState: 0x%08x", (unsigned)hr);
    return pso;
}

static void draw_scene12(struct d12 *d, ID3D12RootSignature *sig, ID3D12PipelineState *pso, D3D12_CPU_DESCRIPTOR_HANDLE rtv,
                         UINT w, UINT h, struct consts *k)
{
    ID3D12GraphicsCommandList *l = d->list;
    D3D12_VIEWPORT vp = { 0, 0, (float)w, (float)h, 0, 1 };
    D3D12_RECT sr = { 0, 0, (LONG)w, (LONG)h };
    float bg[4] = { 0.05f, 0.05f, 0.1f, 1 };
    ID3D12GraphicsCommandList_OMSetRenderTargets(l, 1, &rtv, FALSE, NULL);
    ID3D12GraphicsCommandList_ClearRenderTargetView(l, rtv, bg, 0, NULL);
    ID3D12GraphicsCommandList_SetGraphicsRootSignature(l, sig);
    ID3D12GraphicsCommandList_SetPipelineState(l, pso);
    ID3D12GraphicsCommandList_SetGraphicsRoot32BitConstants(l, 0, 4, k, 0);
    ID3D12GraphicsCommandList_RSSetViewports(l, 1, &vp);
    ID3D12GraphicsCommandList_RSSetScissorRects(l, 1, &sr);
    ID3D12GraphicsCommandList_IASetPrimitiveTopology(l, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
    ID3D12GraphicsCommandList_DrawInstanced(l, 6, 4096, 0, 0);
}

/* A texture of compressed blocks written as R32G32B32A32_UINT, then copied
 * into a BC6H texture, as engines that compress on the GPU do (Wicked
 * Engine's BlockCompress): D3D12 lets a copy reinterpret 128-bit texels as
 * 128-bit BC blocks. Checks Close's result, the device, and the bytes. */
static D3D12_TEXTURE_COPY_LOCATION footprint(ID3D12Resource *r, DXGI_FORMAT f, UINT w, UINT h, UINT pitch, UINT64 offset)
{
    D3D12_TEXTURE_COPY_LOCATION l;
    ZERO(l);
    l.pResource = r; l.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
    l.PlacedFootprint.Offset = offset;
    l.PlacedFootprint.Footprint.Format = f; l.PlacedFootprint.Footprint.Width = w;
    l.PlacedFootprint.Footprint.Height = h; l.PlacedFootprint.Footprint.Depth = 1;
    l.PlacedFootprint.Footprint.RowPitch = pitch;
    return l;
}

static D3D12_TEXTURE_COPY_LOCATION subresource(ID3D12Resource *r, UINT index)
{
    D3D12_TEXTURE_COPY_LOCATION l;
    ZERO(l);
    l.pResource = r; l.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX; l.SubresourceIndex = index;
    return l;
}

static ID3D12Resource *d12_texture(ID3D12Device *dev, UINT w, UINT h, UINT layers, UINT mips, DXGI_FORMAT f)
{
    D3D12_HEAP_PROPERTIES hp;
    ZERO(hp);
    hp.Type = D3D12_HEAP_TYPE_DEFAULT;
    D3D12_RESOURCE_DESC rd;
    ZERO(rd);
    rd.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D; rd.Width = w; rd.Height = h; rd.DepthOrArraySize = layers;
    rd.MipLevels = mips; rd.Format = f; rd.SampleDesc.Count = 1;
    ID3D12Resource *r = NULL;
    ID3D12Device_CreateCommittedResource(dev, &hp, D3D12_HEAP_FLAG_NONE, &rd, D3D12_RESOURCE_STATE_COPY_DEST, NULL,
                                         &IID_ID3D12Resource, (void **)&r);
    return r;
}

static void test_d3d12_block_copy(struct d12 *d)
{
    enum { BC = 64, LAYERS = 6, MIPS = 3, PITCH = 256 /* 16 blocks of 16 bytes */ };
    /* mip m of the BC texture is (BC >> m) texels: (BC >> m) / 4 blocks a side */
    ID3D12Resource *raw = d12_texture(d->dev, BC, BC, LAYERS, 1, DXGI_FORMAT_R32G32B32A32_UINT);
    ID3D12Resource *bc = d12_texture(d->dev, BC, BC, LAYERS, MIPS, DXGI_FORMAT_BC6H_UF16);
    UINT64 size = (UINT64)LAYERS * MIPS * 16 * PITCH;
    ID3D12Resource *up = d12_buffer(d->dev, D3D12_HEAP_TYPE_UPLOAD, size, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_GENERIC_READ);
    ID3D12Resource *rb = d12_buffer(d->dev, D3D12_HEAP_TYPE_READBACK, size, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
    check(raw && bc && up && rb, "D3D12 BC6H and R32G32B32A32_UINT textures");
    if (!raw || !bc || !up || !rb) return;
    UINT *u = NULL;
    ID3D12Resource_Map(up, 0, NULL, (void **)&u);
    for (UINT64 i = 0; i < size / 4; i++) u[i] = (UINT)(i * 2654435761u);
    ID3D12Resource_Unmap(up, 0, NULL);

    ID3D12GraphicsCommandList *l = d->list;
    ID3D12CommandAllocator_Reset(d->alloc[0]);
    ID3D12GraphicsCommandList_Reset(l, d->alloc[0], NULL);
    for (UINT s = 0; s < LAYERS; s++)
        for (UINT m = 0; m < MIPS; m++) {
            UINT blocks = (BC >> m) / 4;
            UINT64 off = (UINT64)(s * MIPS + m) * 16 * PITCH;
            /* the blocks into the raw texture's top-left corner, as a compute shader would write them */
            D3D12_TEXTURE_COPY_LOCATION dst = subresource(raw, s), src = footprint(up, DXGI_FORMAT_R32G32B32A32_UINT, blocks, blocks, PITCH, off);
            ID3D12GraphicsCommandList_CopyTextureRegion(l, &dst, 0, 0, 0, &src, NULL);
            barrier(l, raw, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE);
            /* raw texels -> BC blocks */
            D3D12_BOX box = { 0, 0, 0, blocks, blocks, 1 };
            dst = subresource(bc, m + s * MIPS); src = subresource(raw, s);
            ID3D12GraphicsCommandList_CopyTextureRegion(l, &dst, 0, 0, 0, &src, &box);
            barrier(l, raw, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COPY_DEST);
        }
    barrier(l, bc, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE);
    for (UINT s = 0; s < LAYERS; s++)
        for (UINT m = 0; m < MIPS; m++) {
            UINT64 off = (UINT64)(s * MIPS + m) * 16 * PITCH;
            D3D12_TEXTURE_COPY_LOCATION dst = footprint(rb, DXGI_FORMAT_BC6H_UF16, BC >> m, BC >> m, PITCH, off), src = subresource(bc, m + s * MIPS);
            ID3D12GraphicsCommandList_CopyTextureRegion(l, &dst, 0, 0, 0, &src, NULL);
        }
    HRESULT hr = ID3D12GraphicsCommandList_Close(l);
    if (FAILED(hr)) say("INFO D3D12 block copy: Close returned 0x%08x", (unsigned)hr);
    check(SUCCEEDED(hr), "D3D12 copies between R32G32B32A32_UINT and BC6H recorded (Close succeeded)");
    if (FAILED(hr)) return;
    ID3D12CommandQueue_ExecuteCommandLists(d->q, 1, (ID3D12CommandList **)&l);
    d12_wait(d);
    hr = ID3D12Device_GetDeviceRemovedReason(d->dev);
    if (FAILED(hr)) say("INFO D3D12 block copy: device removed, reason 0x%08x", (unsigned)hr);
    check(SUCCEEDED(hr), "D3D12 device still there after the block copies");
    UINT *got = NULL, *want = NULL;
    int bad = 0;
    ID3D12Resource_Map(up, 0, NULL, (void **)&want);
    if (SUCCEEDED(ID3D12Resource_Map(rb, 0, NULL, (void **)&got))) {
        for (UINT s = 0; s < LAYERS; s++)
            for (UINT m = 0; m < MIPS; m++) {
                UINT blocks = (BC >> m) / 4;
                UINT64 off = (UINT64)(s * MIPS + m) * 16 * PITCH / 4;
                for (UINT y = 0; y < blocks; y++)
                    for (UINT x = 0; x < blocks * 4; x++)
                        bad += got[off + y * PITCH / 4 + x] != want[off + y * PITCH / 4 + x];
            }
        ID3D12Resource_Unmap(rb, 0, NULL);
    }
    ID3D12Resource_Unmap(up, 0, NULL);
    if (bad) say("INFO D3D12 block copy: %d of the words differ", bad);
    check(bad == 0, "D3D12 BC6H blocks copied from R32G32B32A32_UINT texels arrive unchanged");
}

/* The compute shader on a COMPUTE queue and its read-back on a COPY queue,
 * ordered by a fence between the queues, as engines with async compute and
 * a copy queue do (Wicked Engine). Checks each Close and the results. */
static void test_d3d12_queues(struct d12 *d, ID3D12RootSignature *csig, ID3D12PipelineState *pso_cs)
{
    static const D3D12_COMMAND_LIST_TYPE types[2] = { D3D12_COMMAND_LIST_TYPE_COMPUTE, D3D12_COMMAND_LIST_TYPE_COPY };
    static const char *names[2] = { "compute", "copy" };
    ID3D12CommandQueue *q[2] = { 0 };
    ID3D12CommandAllocator *a[2] = { 0 };
    ID3D12GraphicsCommandList *l[2] = { 0 };
    for (int i = 0; i < 2; i++) {
        D3D12_COMMAND_QUEUE_DESC qd;
        ZERO(qd);
        qd.Type = types[i];
        ID3D12Device_CreateCommandQueue(d->dev, &qd, &IID_ID3D12CommandQueue, (void **)&q[i]);
        ID3D12Device_CreateCommandAllocator(d->dev, types[i], &IID_ID3D12CommandAllocator, (void **)&a[i]);
        if (a[i])
            ID3D12Device_CreateCommandList(d->dev, 0, types[i], a[i], i ? NULL : pso_cs, &IID_ID3D12GraphicsCommandList, (void **)&l[i]);
    }
    check(q[0] && q[1] && l[0] && l[1], "D3D12 compute and copy queues and their command lists");
    if (!q[0] || !q[1] || !l[0] || !l[1]) return;

    ID3D12Resource *ub = d12_buffer(d->dev, D3D12_HEAP_TYPE_DEFAULT, CS_N * 4, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    ID3D12Resource *urb = d12_buffer(d->dev, D3D12_HEAP_TYPE_READBACK, CS_N * 4, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
    ID3D12GraphicsCommandList_SetComputeRootSignature(l[0], csig);
    ID3D12GraphicsCommandList_SetComputeRootUnorderedAccessView(l[0], 0, ID3D12Resource_GetGPUVirtualAddress(ub));
    ID3D12GraphicsCommandList_Dispatch(l[0], CS_N / 64, 1, 1);
    /* UAV -> COMMON so the copy queue may read it (implicit promotion there) */
    barrier(l[0], ub, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON);
    ID3D12GraphicsCommandList_CopyBufferRegion(l[1], urb, 0, ub, 0, CS_N * 4);
    HRESULT hr[2];
    for (int i = 0; i < 2; i++) {
        hr[i] = ID3D12GraphicsCommandList_Close(l[i]);
        if (FAILED(hr[i])) say("INFO D3D12 %s queue: Close returned 0x%08x", names[i], (unsigned)hr[i]);
    }
    check(SUCCEEDED(hr[0]), "D3D12 compute queue command list recorded (Close succeeded)");
    check(SUCCEEDED(hr[1]), "D3D12 copy queue command list recorded (Close succeeded)");
    if (FAILED(hr[0]) || FAILED(hr[1])) return;
    ID3D12CommandQueue_ExecuteCommandLists(q[0], 1, (ID3D12CommandList **)&l[0]);
    UINT64 v = ++d->value;
    ID3D12CommandQueue_Signal(q[0], d->fence, v);
    ID3D12CommandQueue_Wait(q[1], d->fence, v);
    ID3D12CommandQueue_ExecuteCommandLists(q[1], 1, (ID3D12CommandList **)&l[1]);
    ID3D12CommandQueue_Signal(q[1], d->fence, ++d->value);
    if (ID3D12Fence_GetCompletedValue(d->fence) < d->value) {
        ID3D12Fence_SetEventOnCompletion(d->fence, d->value, d->event);
        WaitForSingleObject(d->event, 10000);
    }
    HRESULT removed = ID3D12Device_GetDeviceRemovedReason(d->dev);
    if (FAILED(removed)) say("INFO D3D12 queues: device removed, reason 0x%08x", (unsigned)removed);
    check(SUCCEEDED(removed) && ID3D12Fence_GetCompletedValue(d->fence) >= d->value, "D3D12 compute then copy queue ran (fences reached)");
    void *p = NULL;
    if (SUCCEEDED(ID3D12Resource_Map(urb, 0, NULL, &p))) {
        int bad = check_squares(p);
        ID3D12Resource_Unmap(urb, 0, NULL);
        check(bad == 0, "D3D12 compute queue results, read back on the copy queue, right");
    } else check(0, "D3D12 compute queue: reading the buffer back");
}

/* Command lists made closed by ID3D12Device4::CreateCommandList1, then for
 * each frame: allocator Reset, list Reset, a little work, Close, Execute, as
 * Wicked Engine does on its direct, compute and copy queues. */
static void test_d3d12_list1(struct d12 *d)
{
    static const D3D12_COMMAND_LIST_TYPE types[3] = { D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_LIST_TYPE_COMPUTE,
                                                      D3D12_COMMAND_LIST_TYPE_COPY };
    static const char *names[3] = { "direct", "compute", "copy" };
    ID3D12Device4 *dev4 = NULL;
    ID3D12Device_QueryInterface(d->dev, &IID_ID3D12Device4, (void **)&dev4);
    check(dev4 != NULL, "D3D12 ID3D12Device4");
    if (!dev4) return;
    ID3D12Resource *src = d12_buffer(d->dev, D3D12_HEAP_TYPE_DEFAULT, 65536, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
    ID3D12Resource *dst = d12_buffer(d->dev, D3D12_HEAP_TYPE_DEFAULT, 65536, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
    for (int t = 0; t < 3; t++) {
        D3D12_COMMAND_QUEUE_DESC qd;
        ZERO(qd);
        qd.Type = types[t];
        ID3D12CommandQueue *q = NULL;
        ID3D12CommandAllocator *a[2] = { 0 };
        ID3D12GraphicsCommandList *l = NULL;
        ID3D12Device_CreateCommandQueue(d->dev, &qd, &IID_ID3D12CommandQueue, (void **)&q);
        for (int i = 0; i < 2; i++)
            ID3D12Device_CreateCommandAllocator(d->dev, types[t], &IID_ID3D12CommandAllocator, (void **)&a[i]);
        HRESULT hr = ID3D12Device4_CreateCommandList1(dev4, 0, types[t], D3D12_COMMAND_LIST_FLAG_NONE,
                                                      &IID_ID3D12GraphicsCommandList, (void **)&l);
        char what[128];
        wsprintfA(what, "D3D12 %s list made closed by CreateCommandList1", names[t]);
        if (FAILED(hr)) say("INFO D3D12 %s CreateCommandList1: 0x%08x", names[t], (unsigned)hr);
        check(SUCCEEDED(hr) && q && a[0] && a[1], what);
        if (FAILED(hr) || !q || !a[0] || !a[1]) continue;
        int failed = 0;
        for (int frame = 0; frame < 6; frame++) {
            ID3D12CommandAllocator *al = a[frame & 1];
            HRESULT r1 = ID3D12CommandAllocator_Reset(al);
            HRESULT r2 = ID3D12GraphicsCommandList_Reset(l, al, NULL);
            ID3D12GraphicsCommandList_CopyBufferRegion(l, dst, 0, src, 0, 65536);
            HRESULT r3 = ID3D12GraphicsCommandList_Close(l);
            if (FAILED(r1) || FAILED(r2) || FAILED(r3)) {
                if (!failed++) say("INFO D3D12 %s frame %d: allocator Reset 0x%08x, list Reset 0x%08x, Close 0x%08x",
                                   names[t], frame, (unsigned)r1, (unsigned)r2, (unsigned)r3);
                continue;
            }
            ID3D12CommandQueue_ExecuteCommandLists(q, 1, (ID3D12CommandList **)&l);
            UINT64 v = ++d->value;
            ID3D12CommandQueue_Signal(q, d->fence, v);
            /* wait for the frame before last, so the allocator about to be reset is idle */
            if (ID3D12Fence_GetCompletedValue(d->fence) < v) {
                ID3D12Fence_SetEventOnCompletion(d->fence, v, d->event);
                WaitForSingleObject(d->event, 10000);
            }
        }
        wsprintfA(what, "D3D12 %s list: 6 frames of allocator Reset, list Reset, Close", names[t]);
        check(!failed, what);
    }
    HRESULT removed = ID3D12Device_GetDeviceRemovedReason(d->dev);
    if (FAILED(removed)) say("INFO D3D12 CreateCommandList1 lists: device removed, reason 0x%08x", (unsigned)removed);
    check(SUCCEEDED(removed), "D3D12 device still there after the CreateCommandList1 lists");
    ID3D12Device4_Release(dev4);
}

/* Lists reset on this thread, recorded at the same time on worker threads,
 * then closed and run from this thread, as engines with a job system do
 * (Wicked Engine). */
enum { REC_THREADS = 4 };
struct recording {
    ID3D12GraphicsCommandList *list;
    ID3D12RootSignature *sig;
    ID3D12Resource *ub, *urb;
    HANDLE go;
};

static DWORD __stdcall record_on_worker(void *arg)
{
    struct recording *r = arg;
    WaitForSingleObject(r->go, 10000);
    ID3D12GraphicsCommandList_SetComputeRootSignature(r->list, r->sig);
    ID3D12GraphicsCommandList_SetComputeRootUnorderedAccessView(r->list, 0, ID3D12Resource_GetGPUVirtualAddress(r->ub));
    ID3D12GraphicsCommandList_Dispatch(r->list, CS_N / 64, 1, 1);
    barrier(r->list, r->ub, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE);
    ID3D12GraphicsCommandList_CopyBufferRegion(r->list, r->urb, 0, r->ub, 0, CS_N * 4);
    return 0;
}

static void test_d3d12_threads(struct d12 *d, ID3D12RootSignature *csig, ID3D12PipelineState *pso_cs)
{
    struct recording r[REC_THREADS];
    ID3D12CommandAllocator *a[REC_THREADS];
    HANDLE t[REC_THREADS];
    HANDLE go = CreateEventA(NULL, TRUE, FALSE, NULL);
    for (int i = 0; i < REC_THREADS; i++) {
        ZERO(r[i]);
        r[i].sig = csig; r[i].go = go;
        ID3D12Device_CreateCommandAllocator(d->dev, D3D12_COMMAND_LIST_TYPE_DIRECT, &IID_ID3D12CommandAllocator, (void **)&a[i]);
        ID3D12Device_CreateCommandList(d->dev, 0, D3D12_COMMAND_LIST_TYPE_DIRECT, a[i], pso_cs, &IID_ID3D12GraphicsCommandList,
                                       (void **)&r[i].list);
        r[i].ub = d12_buffer(d->dev, D3D12_HEAP_TYPE_DEFAULT, CS_N * 4, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                             D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        r[i].urb = d12_buffer(d->dev, D3D12_HEAP_TYPE_READBACK, CS_N * 4, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
        if (!a[i] || !r[i].list || !r[i].ub || !r[i].urb) { check(0, "D3D12 lists for worker threads"); return; }
        /* made open by CreateCommandList: close, then reset here as a frame starts */
        ID3D12GraphicsCommandList_Close(r[i].list);
        ID3D12CommandAllocator_Reset(a[i]);
        ID3D12GraphicsCommandList_Reset(r[i].list, a[i], pso_cs);
        t[i] = CreateThread(NULL, 0, record_on_worker, &r[i], 0, NULL);
    }
    SetEvent(go);
    for (int i = 0; i < REC_THREADS; i++) WaitForSingleObject(t[i], 10000);
    int closed = 0;
    for (int i = 0; i < REC_THREADS; i++) {
        HRESULT hr = ID3D12GraphicsCommandList_Close(r[i].list);
        if (FAILED(hr)) say("INFO D3D12 list %d recorded on a worker thread: Close returned 0x%08x", i, (unsigned)hr);
        else closed++;
    }
    check(closed == REC_THREADS, "D3D12 lists recorded on worker threads close on the main thread");
    if (closed != REC_THREADS) return;
    ID3D12CommandQueue_ExecuteCommandLists(d->q, REC_THREADS, (ID3D12CommandList **)(ID3D12GraphicsCommandList *[]){
        r[0].list, r[1].list, r[2].list, r[3].list });
    d12_wait(d);
    int bad = 0;
    for (int i = 0; i < REC_THREADS; i++) {
        void *p = NULL;
        if (SUCCEEDED(ID3D12Resource_Map(r[i].urb, 0, NULL, &p))) {
            bad += check_squares(p);
            ID3D12Resource_Unmap(r[i].urb, 0, NULL);
        } else bad++;
    }
    check(bad == 0, "D3D12 results of the lists recorded on worker threads right");
}

/* A render pass that clears a 4x MSAA target and resolves it at its end
 * with a source rectangle, as Wicked Engine's MSAA passes do. The runtime
 * allows a resolve rectangle only on a device with programmable sample
 * positions tier 1 or above (it emulates the resolve with
 * ResolveSubresourceRegion); below that, Close fails with E_FAIL. */
static void test_d3d12_resolve_pass(struct d12 *d)
{
    enum { N = 64 };
    D3D12_FEATURE_DATA_D3D12_OPTIONS2 o2;
    ZERO(o2);
    ID3D12Device_CheckFeatureSupport(d->dev, D3D12_FEATURE_D3D12_OPTIONS2, &o2, sizeof(o2));
    say("INFO D3D12 programmable sample positions tier %d", (int)o2.ProgrammableSamplePositionsTier);
    D3D12_HEAP_PROPERTIES hp;
    ZERO(hp);
    hp.Type = D3D12_HEAP_TYPE_DEFAULT;
    D3D12_RESOURCE_DESC rd;
    ZERO(rd);
    rd.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D; rd.Width = N; rd.Height = N; rd.DepthOrArraySize = 1;
    rd.MipLevels = 1; rd.Format = DXGI_FORMAT_R8G8B8A8_UNORM; rd.SampleDesc.Count = 4;
    rd.Flags = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
    D3D12_CLEAR_VALUE cv;
    ZERO(cv);
    cv.Format = rd.Format; cv.Color[0] = 1.0f; cv.Color[2] = 1.0f; cv.Color[3] = 1.0f; /* magenta */
    ID3D12Resource *ms = NULL, *dst = NULL;
    ID3D12Device_CreateCommittedResource(d->dev, &hp, D3D12_HEAP_FLAG_NONE, &rd, D3D12_RESOURCE_STATE_RENDER_TARGET, &cv,
                                         &IID_ID3D12Resource, (void **)&ms);
    rd.SampleDesc.Count = 1; rd.Flags = D3D12_RESOURCE_FLAG_NONE;
    ID3D12Device_CreateCommittedResource(d->dev, &hp, D3D12_HEAP_FLAG_NONE, &rd, D3D12_RESOURCE_STATE_RESOLVE_DEST, NULL,
                                         &IID_ID3D12Resource, (void **)&dst);
    ID3D12Resource *rb = d12_buffer(d->dev, D3D12_HEAP_TYPE_READBACK, N * N * 4, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
    D3D12_DESCRIPTOR_HEAP_DESC hd;
    ZERO(hd);
    hd.Type = D3D12_DESCRIPTOR_HEAP_TYPE_RTV; hd.NumDescriptors = 1;
    ID3D12DescriptorHeap *rtvs = NULL;
    ID3D12Device_CreateDescriptorHeap(d->dev, &hd, &IID_ID3D12DescriptorHeap, (void **)&rtvs);
    ID3D12GraphicsCommandList4 *l4 = NULL;
    ID3D12GraphicsCommandList_QueryInterface(d->list, &IID_ID3D12GraphicsCommandList4, (void **)&l4);
    check(ms && dst && rb && rtvs && l4, "D3D12 4x MSAA target, resolve target and render pass list");
    if (!ms || !dst || !rb || !rtvs || !l4) return;
    D3D12_CPU_DESCRIPTOR_HANDLE rtv = ID3D12DescriptorHeap_GetCPUDescriptorHandleForHeapStart(rtvs);
    ID3D12Device_CreateRenderTargetView(d->dev, ms, NULL, rtv);

    ID3D12GraphicsCommandList *l = d->list;
    ID3D12CommandAllocator_Reset(d->alloc[2]);
    ID3D12GraphicsCommandList_Reset(l, d->alloc[2], NULL);
    D3D12_RENDER_PASS_ENDING_ACCESS_RESOLVE_SUBRESOURCE_PARAMETERS sub;
    ZERO(sub);
    sub.SrcRect.right = N; sub.SrcRect.bottom = N; /* the whole image, as Wicked passes it: not empty */
    D3D12_RENDER_PASS_RENDER_TARGET_DESC rp;
    ZERO(rp);
    rp.cpuDescriptor = rtv;
    rp.BeginningAccess.Type = D3D12_RENDER_PASS_BEGINNING_ACCESS_TYPE_CLEAR;
    rp.BeginningAccess.Clear.ClearValue = cv;
    rp.EndingAccess.Type = D3D12_RENDER_PASS_ENDING_ACCESS_TYPE_RESOLVE;
    rp.EndingAccess.Resolve.pSrcResource = ms;
    rp.EndingAccess.Resolve.pDstResource = dst;
    rp.EndingAccess.Resolve.SubresourceCount = 1;
    rp.EndingAccess.Resolve.pSubresourceParameters = &sub;
    rp.EndingAccess.Resolve.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
    rp.EndingAccess.Resolve.ResolveMode = D3D12_RESOLVE_MODE_AVERAGE;
    ID3D12GraphicsCommandList4_BeginRenderPass(l4, 1, &rp, NULL, D3D12_RENDER_PASS_FLAG_NONE);
    ID3D12GraphicsCommandList4_EndRenderPass(l4);
    barrier(l, dst, D3D12_RESOURCE_STATE_RESOLVE_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE);
    D3D12_TEXTURE_COPY_LOCATION to = footprint(rb, DXGI_FORMAT_R8G8B8A8_UNORM, N, N, N * 4, 0), from = subresource(dst, 0);
    ID3D12GraphicsCommandList_CopyTextureRegion(l, &to, 0, 0, 0, &from, NULL);
    HRESULT hr = ID3D12GraphicsCommandList_Close(l);
    ID3D12GraphicsCommandList4_Release(l4);
    if (FAILED(hr)) say("INFO D3D12 resolving render pass: Close returned 0x%08x", (unsigned)hr);
    check(SUCCEEDED(hr), "D3D12 render pass resolving 4x MSAA with a source rectangle recorded (Close succeeded)");
    if (FAILED(hr)) return;
    ID3D12CommandQueue_ExecuteCommandLists(d->q, 1, (ID3D12CommandList **)&l);
    d12_wait(d);
    UINT *px = NULL;
    int bad = 0;
    if (SUCCEEDED(ID3D12Resource_Map(rb, 0, NULL, (void **)&px))) {
        for (int i = 0; i < N * N; i++) bad += px[i] != 0xffff00ffu;
        ID3D12Resource_Unmap(rb, 0, NULL);
    } else bad = -1;
    if (bad) say("INFO D3D12 resolving render pass: %d of %d pixels not the clear colour (first 0x%08x)", bad, N * N, px ? px[0] : 0);
    check(bad == 0, "D3D12 render pass resolve: every pixel the clear colour");
}

/* GPU timestamps: the frequency the queue reports against the GPU clock's
 * own rate (two clock calibrations a second apart), and timestamps around a
 * known compute job, which can't take longer than the wall time around its
 * submission. Programs that time their passes (profilers, dynamic
 * resolution) divide by this frequency. */
static void test_d3d12_timestamps(struct d12 *d, ID3D12RootSignature *csig, ID3D12PipelineState *pso_cs)
{
    char a[32], b[32], c[32];
    UINT64 freq = 0, g0 = 0, c0 = 0, g1 = 0, c1 = 0;
    LARGE_INTEGER qf;
    QueryPerformanceFrequency(&qf);
    HRESULT hr = ID3D12CommandQueue_GetTimestampFrequency(d->q, &freq);
    check(SUCCEEDED(hr) && freq, "D3D12 GetTimestampFrequency");
    HRESULT h0 = ID3D12CommandQueue_GetClockCalibration(d->q, &g0, &c0);
    Sleep(1000);
    HRESULT h1 = ID3D12CommandQueue_GetClockCalibration(d->q, &g1, &c1);
    check(SUCCEEDED(h0) && SUCCEEDED(h1) && c1 > c0, "D3D12 GetClockCalibration");
    if (SUCCEEDED(hr) && freq && SUCCEEDED(h0) && SUCCEEDED(h1) && c1 > c0) {
        double rate = (double)(g1 - g0) * (double)qf.QuadPart / (double)(c1 - c0);
        say("INFO D3D12 timestamp frequency %s MHz reported; the GPU clock ran at %s MHz over 1 s of clock calibration",
            fmt2(freq / 1e6, a), fmt2(rate / 1e6, b));
        check(rate > freq * 0.98 && rate < freq * 1.02, "D3D12 timestamp frequency matches the GPU clock's rate (within 2%)");
    }

    D3D12_QUERY_HEAP_DESC qd;
    ZERO(qd);
    qd.Type = D3D12_QUERY_HEAP_TYPE_TIMESTAMP;
    qd.Count = 2;
    ID3D12QueryHeap *heap = NULL;
    ID3D12Device_CreateQueryHeap(d->dev, &qd, &IID_ID3D12QueryHeap, (void **)&heap);
    ID3D12Resource *ub = d12_buffer(d->dev, D3D12_HEAP_TYPE_DEFAULT, CS_N * 4, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    ID3D12Resource *rb = d12_buffer(d->dev, D3D12_HEAP_TYPE_READBACK, 16, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
    check(heap && ub && rb, "D3D12 timestamp query heap");
    if (!heap || !ub || !rb) return;
    ID3D12CommandAllocator_Reset(d->alloc[0]);
    ID3D12GraphicsCommandList_Reset(d->list, d->alloc[0], pso_cs);
    ID3D12GraphicsCommandList_SetComputeRootSignature(d->list, csig);
    ID3D12GraphicsCommandList_SetComputeRootUnorderedAccessView(d->list, 0, ID3D12Resource_GetGPUVirtualAddress(ub));
    ID3D12GraphicsCommandList_EndQuery(d->list, heap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
    for (int i = 0; i < 400; i++) ID3D12GraphicsCommandList_Dispatch(d->list, CS_N / 64, 1, 1);
    ID3D12GraphicsCommandList_EndQuery(d->list, heap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
    ID3D12GraphicsCommandList_ResolveQueryData(d->list, heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, rb, 0);
    ID3D12GraphicsCommandList_Close(d->list);
    double t0 = now_ms();
    ID3D12CommandQueue_ExecuteCommandLists(d->q, 1, (ID3D12CommandList **)&d->list);
    d12_wait(d);
    double wall = now_ms() - t0;
    UINT64 *ts = NULL;
    if (SUCCEEDED(ID3D12Resource_Map(rb, 0, NULL, (void **)&ts))) {
        double gpu = freq ? (double)(ts[1] - ts[0]) * 1000.0 / (double)freq : 0;
        ID3D12Resource_Unmap(rb, 0, NULL);
        say("INFO D3D12 400 dispatches of 1M threads: %s ms by GPU timestamps, %s ms from submission to fence (%s x)",
            fmt2(gpu, a), fmt2(wall, b), fmt2(wall > 0 ? gpu / wall : 0, c));
        check(gpu > 0 && gpu <= wall * 1.02 + 0.5, "D3D12 timestamps time a job within its wall time");
    } else check(0, "D3D12 timestamps: reading the queries back");
    ID3D12Resource_Release(rb);
    ID3D12Resource_Release(ub);
    ID3D12QueryHeap_Release(heap);
}

static void test_d3d12(IDXGIAdapter1 *adapter, IDXGIFactory4 *factory)
{
    char a[32];
    struct d12 d;
    ZERO(d);
    HRESULT hr = D3D12CreateDevice((IUnknown *)adapter, D3D_FEATURE_LEVEL_11_0, &IID_ID3D12Device, (void **)&d.dev);
    check(SUCCEEDED(hr), "D3D12 device on the adapter");
    if (FAILED(hr)) { say("INFO D3D12CreateDevice: 0x%08x", (unsigned)hr); return; }

    D3D_FEATURE_LEVEL want[] = { D3D_FEATURE_LEVEL_12_2, D3D_FEATURE_LEVEL_12_1, D3D_FEATURE_LEVEL_12_0,
                                 D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0 };
    D3D12_FEATURE_DATA_FEATURE_LEVELS fl = { ARRAYSIZE(want), want, 0 };
    if (SUCCEEDED(ID3D12Device_CheckFeatureSupport(d.dev, D3D12_FEATURE_FEATURE_LEVELS, &fl, sizeof(fl))))
        say("INFO D3D12 max feature level %d_%d", (fl.MaxSupportedFeatureLevel >> 12) & 0xf, (fl.MaxSupportedFeatureLevel >> 8) & 0xf);
    D3D12_FEATURE_DATA_SHADER_MODEL sm = { D3D_SHADER_MODEL_6_6 };
    if (SUCCEEDED(ID3D12Device_CheckFeatureSupport(d.dev, D3D12_FEATURE_SHADER_MODEL, &sm, sizeof(sm))))
        say("INFO D3D12 highest shader model %d.%d", (sm.HighestShaderModel >> 4) & 0xf, sm.HighestShaderModel & 0xf);
    D3D12_FEATURE_DATA_D3D12_OPTIONS o;
    ZERO(o);
    if (SUCCEEDED(ID3D12Device_CheckFeatureSupport(d.dev, D3D12_FEATURE_D3D12_OPTIONS, &o, sizeof(o))))
        say("INFO D3D12 resource binding tier %d, tiled resources tier %d, typed UAV loads %d",
            o.ResourceBindingTier, o.TiledResourcesTier, o.TypedUAVLoadAdditionalFormats);
    /* What an engine picks its paths by: an advertised feature it uses but
     * that the driver can't carry fails the first command list using it. */
    {
        D3D12_FEATURE_DATA_D3D12_OPTIONS1 o1; D3D12_FEATURE_DATA_D3D12_OPTIONS4 o4; D3D12_FEATURE_DATA_D3D12_OPTIONS5 o5;
        D3D12_FEATURE_DATA_D3D12_OPTIONS6 o6; D3D12_FEATURE_DATA_D3D12_OPTIONS7 o7; D3D12_FEATURE_DATA_D3D12_OPTIONS12 o12;
        ZERO(o1); ZERO(o4); ZERO(o5); ZERO(o6); ZERO(o7); ZERO(o12);
#define FEAT(f, v) SUCCEEDED(ID3D12Device_CheckFeatureSupport(d.dev, f, &v, sizeof(v)))
        int h1 = FEAT(D3D12_FEATURE_D3D12_OPTIONS1, o1), h4 = FEAT(D3D12_FEATURE_D3D12_OPTIONS4, o4);
        int h5 = FEAT(D3D12_FEATURE_D3D12_OPTIONS5, o5), h6 = FEAT(D3D12_FEATURE_D3D12_OPTIONS6, o6);
        int h7 = FEAT(D3D12_FEATURE_D3D12_OPTIONS7, o7), h12 = FEAT(D3D12_FEATURE_D3D12_OPTIONS12, o12);
#undef FEAT
        say("INFO D3D12 wave ops %d (lanes %u-%u), native 16-bit %d, render passes tier %d, raytracing tier 0x%x",
            h1 ? o1.WaveOps : -1, o1.WaveLaneCountMin, o1.WaveLaneCountMax, h4 ? o4.Native16BitShaderOpsSupported : -1,
            h5 ? (int)o5.RenderPassesTier : -1, h5 ? (unsigned)o5.RaytracingTier : 0xffffffffu);
        say("INFO D3D12 variable shading rate tier %d, mesh shader tier 0x%x, sampler feedback tier 0x%x, enhanced barriers %d",
            h6 ? (int)o6.VariableShadingRateTier : -1, h7 ? (unsigned)o7.MeshShaderTier : 0xffffffffu,
            h7 ? (unsigned)o7.SamplerFeedbackTier : 0xffffffffu, h12 ? o12.EnhancedBarriersSupported : -1);
    }

    D3D12_COMMAND_QUEUE_DESC qd;
    ZERO(qd);
    qd.Type = D3D12_COMMAND_LIST_TYPE_DIRECT;
    ID3D12Device_CreateCommandQueue(d.dev, &qd, &IID_ID3D12CommandQueue, (void **)&d.q);
    for (int i = 0; i < 3; i++)
        ID3D12Device_CreateCommandAllocator(d.dev, D3D12_COMMAND_LIST_TYPE_DIRECT, &IID_ID3D12CommandAllocator, (void **)&d.alloc[i]);
    ID3D12Device_CreateCommandList(d.dev, 0, D3D12_COMMAND_LIST_TYPE_DIRECT, d.alloc[0], NULL,
                                   &IID_ID3D12GraphicsCommandList, (void **)&d.list);
    ID3D12Device_CreateFence(d.dev, 0, D3D12_FENCE_FLAG_NONE, &IID_ID3D12Fence, (void **)&d.fence);
    d.event = CreateEventA(NULL, FALSE, FALSE, NULL);
    check(d.q && d.list && d.fence, "D3D12 queue, command list and fence");
    if (!d.q || !d.list || !d.fence) return;

    ID3DBlob *vsf = compile("vs_full", "vs_5_0"), *psf = compile("ps_full", "ps_5_0");
    ID3DBlob *vss = compile("vs_scene", "vs_5_0"), *pss = compile("ps_scene", "ps_5_0");
    ID3DBlob *csb = compile("cs", "cs_5_0");
    if (!vsf || !psf || !vss || !pss || !csb) return;
    ID3D12RootSignature *gsig = root_signature(d.dev, 0), *csig = root_signature(d.dev, 1);
    check(gsig && csig, "D3D12 root signatures");
    ID3D12PipelineState *pso_full = graphics_pso(d.dev, gsig, vsf, psf, DXGI_FORMAT_R8G8B8A8_UNORM);
    ID3D12PipelineState *pso_off = graphics_pso(d.dev, gsig, vss, pss, DXGI_FORMAT_R8G8B8A8_UNORM);
    ID3D12PipelineState *pso_win = graphics_pso(d.dev, gsig, vss, pss, DXGI_FORMAT_B8G8R8A8_UNORM);
    D3D12_COMPUTE_PIPELINE_STATE_DESC cd;
    ZERO(cd);
    cd.pRootSignature = csig;
    cd.CS.pShaderBytecode = ID3D10Blob_GetBufferPointer(csb); cd.CS.BytecodeLength = ID3D10Blob_GetBufferSize(csb);
    ID3D12PipelineState *pso_cs = NULL;
    ID3D12Device_CreateComputePipelineState(d.dev, &cd, &IID_ID3D12PipelineState, (void **)&pso_cs);
    check(pso_full && pso_off && pso_win && pso_cs, "D3D12 pipeline states");
    if (!pso_full || !pso_off || !pso_win || !pso_cs) return;

    D3D12_DESCRIPTOR_HEAP_DESC hd;
    ZERO(hd);
    hd.Type = D3D12_DESCRIPTOR_HEAP_TYPE_RTV; hd.NumDescriptors = 8;
    ID3D12DescriptorHeap *rtvs;
    ID3D12Device_CreateDescriptorHeap(d.dev, &hd, &IID_ID3D12DescriptorHeap, (void **)&rtvs);
    UINT rtv_step = ID3D12Device_GetDescriptorHandleIncrementSize(d.dev, D3D12_DESCRIPTOR_HEAP_TYPE_RTV);
    D3D12_CPU_DESCRIPTOR_HANDLE rtv0 = ID3D12DescriptorHeap_GetCPUDescriptorHandleForHeapStart(rtvs);
#define RTV(i) ((D3D12_CPU_DESCRIPTOR_HANDLE){ rtv0.ptr + (i) * rtv_step })

    /* drawing, checked */
    ID3D12Resource *rt = d12_target(d.dev, TEX, TEX, DXGI_FORMAT_R8G8B8A8_UNORM);
    ID3D12Resource *rb = d12_buffer(d.dev, D3D12_HEAP_TYPE_READBACK, TEX * TEX * 4, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
    ID3D12Device_CreateRenderTargetView(d.dev, rt, NULL, RTV(0));
    {
        ID3D12GraphicsCommandList *l = d.list;
        D3D12_VIEWPORT vp = { 0, 0, TEX, TEX, 0, 1 };
        D3D12_RECT sr = { 0, 0, TEX, TEX };
        float black[4] = { 0, 0, 0, 0 };
        D3D12_CPU_DESCRIPTOR_HANDLE h = RTV(0);
        ID3D12GraphicsCommandList_OMSetRenderTargets(l, 1, &h, FALSE, NULL);
        ID3D12GraphicsCommandList_ClearRenderTargetView(l, h, black, 0, NULL);
        ID3D12GraphicsCommandList_SetGraphicsRootSignature(l, gsig);
        ID3D12GraphicsCommandList_SetPipelineState(l, pso_full);
        ID3D12GraphicsCommandList_RSSetViewports(l, 1, &vp);
        ID3D12GraphicsCommandList_RSSetScissorRects(l, 1, &sr);
        ID3D12GraphicsCommandList_IASetPrimitiveTopology(l, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        ID3D12GraphicsCommandList_DrawInstanced(l, 3, 1, 0, 0);
        barrier(l, rt, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE);
        D3D12_TEXTURE_COPY_LOCATION dst, src;
        ZERO(dst); ZERO(src);
        dst.pResource = rb; dst.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
        dst.PlacedFootprint.Footprint.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
        dst.PlacedFootprint.Footprint.Width = TEX; dst.PlacedFootprint.Footprint.Height = TEX;
        dst.PlacedFootprint.Footprint.Depth = 1; dst.PlacedFootprint.Footprint.RowPitch = TEX * 4;
        src.pResource = rt; src.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
        ID3D12GraphicsCommandList_CopyTextureRegion(l, &dst, 0, 0, 0, &src, NULL);
        barrier(l, rt, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_RENDER_TARGET);
        d12_submit(&d);
        d12_wait(&d);
        void *p = NULL;
        if (SUCCEEDED(ID3D12Resource_Map(rb, 0, NULL, &p))) {
            int bad = check_gradient(p, TEX * 4);
            ID3D12Resource_Unmap(rb, 0, NULL);
            check(bad == 0, "D3D12 drawing: every pixel of the gradient right");
        } else check(0, "D3D12 drawing: reading the texture back");
    }

    /* the same drawing inside a render pass (BeginRenderPass/EndRenderPass,
     * ID3D12GraphicsCommandList4), as Wicked Engine draws every pass; the
     * runtime emulates render passes for a driver at tier 0 */
    {
        ID3D12GraphicsCommandList4 *l4 = NULL;
        ID3D12GraphicsCommandList_QueryInterface(d.list, &IID_ID3D12GraphicsCommandList4, (void **)&l4);
        check(l4 != NULL, "D3D12 ID3D12GraphicsCommandList4");
        if (l4) {
            ID3D12GraphicsCommandList *l = d.list;
            ID3D12CommandAllocator_Reset(d.alloc[1]);
            ID3D12GraphicsCommandList_Reset(l, d.alloc[1], pso_full);
            D3D12_VIEWPORT vp = { 0, 0, TEX, TEX, 0, 1 };
            D3D12_RECT sr = { 0, 0, TEX, TEX };
            D3D12_RENDER_PASS_RENDER_TARGET_DESC rp;
            ZERO(rp);
            rp.cpuDescriptor = RTV(0);
            rp.BeginningAccess.Type = D3D12_RENDER_PASS_BEGINNING_ACCESS_TYPE_CLEAR;
            rp.BeginningAccess.Clear.ClearValue.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
            rp.EndingAccess.Type = D3D12_RENDER_PASS_ENDING_ACCESS_TYPE_PRESERVE;
            ID3D12GraphicsCommandList4_BeginRenderPass(l4, 1, &rp, NULL, D3D12_RENDER_PASS_FLAG_NONE);
            ID3D12GraphicsCommandList_SetGraphicsRootSignature(l, gsig);
            ID3D12GraphicsCommandList_RSSetViewports(l, 1, &vp);
            ID3D12GraphicsCommandList_RSSetScissorRects(l, 1, &sr);
            ID3D12GraphicsCommandList_IASetPrimitiveTopology(l, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ID3D12GraphicsCommandList_DrawInstanced(l, 3, 1, 0, 0);
            ID3D12GraphicsCommandList4_EndRenderPass(l4);
            barrier(l, rt, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE);
            D3D12_TEXTURE_COPY_LOCATION dst, src;
            ZERO(dst); ZERO(src);
            dst.pResource = rb; dst.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
            dst.PlacedFootprint.Footprint.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
            dst.PlacedFootprint.Footprint.Width = TEX; dst.PlacedFootprint.Footprint.Height = TEX;
            dst.PlacedFootprint.Footprint.Depth = 1; dst.PlacedFootprint.Footprint.RowPitch = TEX * 4;
            src.pResource = rt; src.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
            ID3D12GraphicsCommandList_CopyTextureRegion(l, &dst, 0, 0, 0, &src, NULL);
            barrier(l, rt, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_RENDER_TARGET);
            HRESULT hr = ID3D12GraphicsCommandList_Close(l);
            if (FAILED(hr)) say("INFO D3D12 render pass: Close returned 0x%08x", (unsigned)hr);
            check(SUCCEEDED(hr), "D3D12 render pass recorded (Close succeeded)");
            if (SUCCEEDED(hr)) {
                ID3D12CommandQueue_ExecuteCommandLists(d.q, 1, (ID3D12CommandList **)&l);
                d12_wait(&d);
                void *p = NULL;
                if (SUCCEEDED(ID3D12Resource_Map(rb, 0, NULL, &p))) {
                    int bad = check_gradient(p, TEX * 4);
                    ID3D12Resource_Unmap(rb, 0, NULL);
                    check(bad == 0, "D3D12 render pass drawing: every pixel of the gradient right");
                } else check(0, "D3D12 render pass: reading the texture back");
            }
            ID3D12GraphicsCommandList4_Release(l4);
        }
    }

    /* compute, checked */
    {
        ID3D12Resource *ub = d12_buffer(d.dev, D3D12_HEAP_TYPE_DEFAULT, CS_N * 4, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        ID3D12Resource *urb = d12_buffer(d.dev, D3D12_HEAP_TYPE_READBACK, CS_N * 4, D3D12_RESOURCE_FLAG_NONE,
                                         D3D12_RESOURCE_STATE_COPY_DEST);
        ID3D12CommandAllocator_Reset(d.alloc[0]);
        ID3D12GraphicsCommandList_Reset(d.list, d.alloc[0], pso_cs);
        ID3D12GraphicsCommandList_SetComputeRootSignature(d.list, csig);
        ID3D12GraphicsCommandList_SetComputeRootUnorderedAccessView(d.list, 0, ID3D12Resource_GetGPUVirtualAddress(ub));
        ID3D12GraphicsCommandList_Dispatch(d.list, CS_N / 64, 1, 1);
        barrier(d.list, ub, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE);
        ID3D12GraphicsCommandList_CopyBufferRegion(d.list, urb, 0, ub, 0, CS_N * 4);
        d12_submit(&d);
        d12_wait(&d);
        void *p = NULL;
        if (SUCCEEDED(ID3D12Resource_Map(urb, 0, NULL, &p))) {
            int bad = check_squares(p);
            ID3D12Resource_Unmap(urb, 0, NULL);
            check(bad == 0, "D3D12 compute: all 1048576 results right");
        } else check(0, "D3D12 compute: reading the buffer back");
    }

    struct consts k = { 0, 1280.0f / 720.0f, { 0, 0 } };

    /* presenting */
    HWND win = make_window("lyon-d3dtest: Direct3D 12");
    DXGI_SWAP_CHAIN_DESC1 sd;
    ZERO(sd);
    sd.Width = 1280; sd.Height = 720; sd.Format = DXGI_FORMAT_B8G8R8A8_UNORM; sd.SampleDesc.Count = 1;
    sd.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT; sd.BufferCount = 3; sd.SwapEffect = DXGI_SWAP_EFFECT_FLIP_DISCARD;
    IDXGISwapChain1 *sc1 = NULL;
    IDXGISwapChain3 *sc = NULL;
    hr = IDXGIFactory4_CreateSwapChainForHwnd(factory, (IUnknown *)d.q, win, &sd, NULL, NULL, &sc1);
    if (SUCCEEDED(hr)) hr = IDXGISwapChain1_QueryInterface(sc1, &IID_IDXGISwapChain3, (void **)&sc);
    check(SUCCEEDED(hr), "D3D12 flip-model swapchain");
    if (SUCCEEDED(hr)) {
        ID3D12Resource *bb[3];
        for (int i = 0; i < 3; i++) {
            IDXGISwapChain3_GetBuffer(sc, i, &IID_ID3D12Resource, (void **)&bb[i]);
            ID3D12Device_CreateRenderTargetView(d.dev, bb[i], NULL, RTV(1 + i));
        }
        UINT64 done_at[3] = { 0, 0, 0 };
        double start = now_ms();
        int n = 0, present_fail = 0;
        while (now_ms() - start < PRESENT_SECS * 1000 && n < MAX_FRAMES) {
            pump();
            UINT i = IDXGISwapChain3_GetCurrentBackBufferIndex(sc);
            if (ID3D12Fence_GetCompletedValue(d.fence) < done_at[i]) {
                ID3D12Fence_SetEventOnCompletion(d.fence, done_at[i], d.event);
                WaitForSingleObject(d.event, 10000);
            }
            ID3D12CommandAllocator_Reset(d.alloc[i]);
            ID3D12GraphicsCommandList_Reset(d.list, d.alloc[i], NULL);
            barrier(d.list, bb[i], D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET);
            k.t = (float)((now_ms() - start) / 1000.0);
            draw_scene12(&d, gsig, pso_win, RTV(1 + i), 1280, 720, &k);
            barrier(d.list, bb[i], D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_PRESENT);
            d12_submit(&d);
            if (FAILED(IDXGISwapChain3_Present(sc, 1, 0))) present_fail++;
            done_at[i] = ++d.value;
            ID3D12CommandQueue_Signal(d.q, d.fence, d.value);
            frame_at[n++] = now_ms();
        }
        double secs = (frame_at[n - 1] - start) / 1000.0;
        d12_wait(&d);
        check(present_fail == 0, "D3D12 every Present succeeded");
        report_frames("D3D12", n, secs);
        for (int i = 0; i < 3; i++) ID3D12Resource_Release(bb[i]);
        IDXGISwapChain3_Release(sc);
        IDXGISwapChain1_Release(sc1);
    }
    DestroyWindow(win);
    pump();

    /* throughput */
    {
        ID3D12Resource *off = d12_target(d.dev, 1280, 720, DXGI_FORMAT_R8G8B8A8_UNORM);
        ID3D12Device_CreateRenderTargetView(d.dev, off, NULL, RTV(5));
        double t0 = now_ms();
        for (int f = 0; f < OFFSCREEN_FRAMES; f += 60) {
            ID3D12CommandAllocator_Reset(d.alloc[0]);
            ID3D12GraphicsCommandList_Reset(d.list, d.alloc[0], NULL);
            for (int j = 0; j < 60; j++) {
                k.t = (f + j) / 120.0f;
                draw_scene12(&d, gsig, pso_off, RTV(5), 1280, 720, &k);
            }
            d12_submit(&d);
            d12_wait(&d);
        }
        double t1 = now_ms();
        ID3D12CommandAllocator_Reset(d.alloc[0]);
        ID3D12GraphicsCommandList_Reset(d.list, d.alloc[0], NULL);
        barrier(d.list, off, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE);
        D3D12_TEXTURE_COPY_LOCATION dst, src;
        ZERO(dst); ZERO(src);
        dst.pResource = rb; dst.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
        dst.PlacedFootprint.Footprint.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
        dst.PlacedFootprint.Footprint.Width = TEX; dst.PlacedFootprint.Footprint.Height = TEX;
        dst.PlacedFootprint.Footprint.Depth = 1; dst.PlacedFootprint.Footprint.RowPitch = TEX * 4;
        src.pResource = off; src.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
        D3D12_BOX box = { 0, 0, 0, TEX, TEX, 1 };
        ID3D12GraphicsCommandList_CopyTextureRegion(d.list, &dst, 0, 0, 0, &src, &box);
        d12_submit(&d);
        d12_wait(&d);
        int coloured = 0;
        void *p = NULL;
        if (SUCCEEDED(ID3D12Resource_Map(rb, 0, NULL, &p))) {
            coloured = scene_drawn(p, TEX * 4, 0);
            ID3D12Resource_Unmap(rb, 0, NULL);
        }
        check(coloured > 1000, "D3D12 offscreen frames drawn (quads in the read-back corner)");
        say("INFO D3D12 offscreen: %s frames/s (1280x720, %d frames of 4096 quads)", fmt2(OFFSCREEN_FRAMES * 1000.0 / (t1 - t0), a), OFFSCREEN_FRAMES);
        ID3D12Resource_Release(off);
    }
    test_d3d12_block_copy(&d);
    test_d3d12_queues(&d, csig, pso_cs);
    test_d3d12_list1(&d);
    test_d3d12_threads(&d, csig, pso_cs);
    test_d3d12_resolve_pass(&d);
    test_d3d12_timestamps(&d, csig, pso_cs);
    ID3D12Device_Release(d.dev);
}

/* ---- main ----------------------------------------------------------- */

void __stdcall start(void)
{
    open_results("C:\\lyon\\d3dtest.txt");

    SetProcessDPIAware();
    IDXGIFactory4 *factory = NULL;
    HRESULT hr = CreateDXGIFactory1(&IID_IDXGIFactory4, (void **)&factory);
    check(SUCCEEDED(hr), "DXGI factory (IDXGIFactory4)");
    if (FAILED(hr)) ExitProcess(failures);
    IDXGIAdapter1 *adapter = NULL;
    for (UINT i = 0; IDXGIFactory4_EnumAdapters1(factory, i, &adapter) != DXGI_ERROR_NOT_FOUND; i++) {
        DXGI_ADAPTER_DESC1 ad;
        IDXGIAdapter1_GetDesc1(adapter, &ad);
        char name[128];
        WideCharToMultiByte(CP_UTF8, 0, ad.Description, -1, name, sizeof(name), NULL, NULL);
        say("INFO adapter %u: %s (vendor %04x device %04x, %u MiB dedicated, %u MiB shared%s)", i, name, ad.VendorId,
            ad.DeviceId, (unsigned)(ad.DedicatedVideoMemory >> 20), (unsigned)(ad.SharedSystemMemory >> 20),
            (ad.Flags & DXGI_ADAPTER_FLAG_SOFTWARE) ? ", software" : "");
        IDXGIAdapter1_Release(adapter);
    }
    hr = IDXGIFactory4_EnumAdapters1(factory, 0, &adapter);
    DXGI_ADAPTER_DESC1 ad;
    IDXGIAdapter1_GetDesc1(adapter, &ad);
    check(SUCCEEDED(hr) && !(ad.Flags & DXGI_ADAPTER_FLAG_SOFTWARE) && ad.VendorId != 0x1414,
          "the first adapter is a hardware GPU (not Microsoft Basic Render)");

    test_d3d11(adapter, (IDXGIFactory2 *)factory);
    test_d3d12(adapter, factory);

    finish();
}

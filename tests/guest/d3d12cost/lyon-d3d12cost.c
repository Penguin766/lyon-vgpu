/* lyon-d3d12cost: what each kind of Direct3D 12 call costs the calling
 * thread in a lyon-vgpu guest, where the UMD encodes calls for the host.
 *
 * For each call it times a loop and reports microseconds per call, both of
 * wall time and of the thread's CPU time: wall well above CPU means the
 * call waits (for a reply from the host, or for ring space); CPU alone is
 * the cost of encoding it. The last part records "frames" of many small
 * dispatches, as a renderer would, and submits them.
 *
 * Usage: lyon-d3d12cost.exe [RESULTS]  (default C:\lyon\d3d12cost.txt)
 * Built by scripts/build-guest-tests.sh, like lyon-d3dtest. */

#define COBJMACROS
#define WIDL_C_INLINE_WRAPPERS
#define WIN32_LEAN_AND_MEAN
#include <initguid.h>
#include <windows.h>
#include <dxgi1_4.h>
#include <d3d12.h>
#include <d3dcompiler.h>

#include "../common/lyon-test.h"

static const char hlsl[] =
    "cbuffer c : register(b0) { uint k; };\n"
    "RWStructuredBuffer<uint> o : register(u0);\n"
    "Buffer<uint> t : register(t0);\n"
    "[numthreads(64, 1, 1)] void cs(uint3 i : SV_DispatchThreadID) { o[i.x] = i.x * k + t[0]; }\n";

static ID3D12Device *dev;
static ID3D12CommandQueue *q;
static ID3D12Fence *fence;
static UINT64 fence_value;
static HANDLE event;

/* thread CPU time in ms */
static double cpu_ms(void)
{
    FILETIME c, e, k, u;
    GetThreadTimes(GetCurrentThread(), &c, &e, &k, &u);
    ULARGE_INTEGER a, b;
    a.LowPart = k.dwLowDateTime; a.HighPart = k.dwHighDateTime;
    b.LowPart = u.dwLowDateTime; b.HighPart = u.dwHighDateTime;
    return (double)(a.QuadPart + b.QuadPart) / 10000.0;
}

static double t_wall, t_cpu;
static void begin(void) { t_cpu = cpu_ms(); t_wall = now_ms(); }
static void end(const char *what, int n)
{
    double w = now_ms() - t_wall, c = cpu_ms() - t_cpu;
    char a[32], b[32];
    say("%-58s %8s us wall %8s us CPU  (%d calls)", what, fmt2(w * 1000.0 / n, a), fmt2(c * 1000.0 / n, b), n);
}

static void wait_idle(void)
{
    UINT64 v = ++fence_value;
    ID3D12CommandQueue_Signal(q, fence, v);
    if (ID3D12Fence_GetCompletedValue(fence) < v) {
        ID3D12Fence_SetEventOnCompletion(fence, v, event);
        WaitForSingleObject(event, 10000);
    }
}

static ID3D12Resource *buffer(D3D12_HEAP_TYPE heap, UINT64 size, D3D12_RESOURCE_FLAGS flags, D3D12_RESOURCE_STATES state)
{
    D3D12_HEAP_PROPERTIES hp;
    ZERO(hp);
    hp.Type = heap;
    D3D12_RESOURCE_DESC rd;
    ZERO(rd);
    rd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
    rd.Width = size; rd.Height = 1; rd.DepthOrArraySize = 1; rd.MipLevels = 1;
    rd.SampleDesc.Count = 1; rd.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR; rd.Flags = flags;
    ID3D12Resource *r = NULL;
    ID3D12Device_CreateCommittedResource(dev, &hp, D3D12_HEAP_FLAG_NONE, &rd, state, NULL, &IID_ID3D12Resource, (void **)&r);
    return r;
}

static ID3D12DescriptorHeap *heap(D3D12_DESCRIPTOR_HEAP_TYPE type, UINT n, int visible)
{
    D3D12_DESCRIPTOR_HEAP_DESC hd;
    ZERO(hd);
    hd.Type = type; hd.NumDescriptors = n;
    hd.Flags = visible ? D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE : D3D12_DESCRIPTOR_HEAP_FLAG_NONE;
    ID3D12DescriptorHeap *h = NULL;
    ID3D12Device_CreateDescriptorHeap(dev, &hd, &IID_ID3D12DescriptorHeap, (void **)&h);
    return h;
}

#define N_CALLS 20000
#define N_SLOW 500
#define FRAME_DISPATCHES 2000
#define FRAMES 60

void __stdcall start(void)
{
    char path[MAX_PATH] = "C:\\lyon\\d3d12cost.txt";
    const char *cl = GetCommandLineA();
    if (*cl == '"') { cl++; while (*cl && *cl != '"') cl++; if (*cl) cl++; }
    else while (*cl && *cl != ' ') cl++;
    while (*cl == ' ') cl++;
    /* RESULTS [lists|upload N]: the second form creates N direct command
     * lists (or 64 KiB upload buffers) 20 ms apart and times each, for a
     * host trace to line up with. */
    int one_by_one = 0, one_n = 0;
    if (*cl) {
        int i = 0;
        while (cl[i] && cl[i] != ' ' && i < MAX_PATH - 1) { path[i] = cl[i]; i++; }
        path[i] = 0;
        const char *m = cl + i;
        while (*m == ' ') m++;
        if (m[0] == 'l') one_by_one = 1;
        if (m[0] == 'u') one_by_one = 2;
        if (m[0] == 'b') one_by_one = 3; /* direct lists back to back, for a stack sampler */
        if (m[0] == 'r') one_by_one = 4; /* N direct lists created, then released, each timed */
        while (*m && *m != ' ') m++;
        while (*m == ' ') m++;
        while (*m >= '0' && *m <= '9') one_n = one_n * 10 + (*m++ - '0');
    }
    out_file = CreateFileA(path, GENERIC_WRITE, FILE_SHARE_READ, NULL, CREATE_ALWAYS, 0, NULL);
    SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);

    IDXGIFactory4 *factory = NULL;
    CreateDXGIFactory1(&IID_IDXGIFactory4, (void **)&factory);
    IDXGIAdapter1 *adapter = NULL;
    if (factory) IDXGIFactory4_EnumAdapters1(factory, 0, &adapter);
    HRESULT hr = D3D12CreateDevice((IUnknown *)adapter, D3D_FEATURE_LEVEL_11_0, &IID_ID3D12Device, (void **)&dev);
    check(SUCCEEDED(hr), "D3D12 device");
    if (FAILED(hr)) ExitProcess(1);

    D3D12_COMMAND_QUEUE_DESC qd;
    ZERO(qd);
    qd.Type = D3D12_COMMAND_LIST_TYPE_DIRECT;
    ID3D12Device_CreateCommandQueue(dev, &qd, &IID_ID3D12CommandQueue, (void **)&q);
    ID3D12Device_CreateFence(dev, 0, D3D12_FENCE_FLAG_NONE, &IID_ID3D12Fence, (void **)&fence);
    event = CreateEventA(NULL, FALSE, FALSE, NULL);
    ID3D12CommandAllocator *alloc[2] = { NULL, NULL };
    for (int i = 0; i < 2; i++)
        ID3D12Device_CreateCommandAllocator(dev, D3D12_COMMAND_LIST_TYPE_DIRECT, &IID_ID3D12CommandAllocator, (void **)&alloc[i]);
    ID3D12GraphicsCommandList *list = NULL;
    ID3D12Device_CreateCommandList(dev, 0, D3D12_COMMAND_LIST_TYPE_DIRECT, alloc[0], NULL, &IID_ID3D12GraphicsCommandList, (void **)&list);
    ID3D12GraphicsCommandList_Close(list);

    /* root signature: root constant (b0), UAV table (u0), SRV table (t0) */
    D3D12_DESCRIPTOR_RANGE ranges[2];
    ZERO(ranges);
    ranges[0].RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_UAV; ranges[0].NumDescriptors = 1;
    ranges[1].RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_SRV; ranges[1].NumDescriptors = 1;
    D3D12_ROOT_PARAMETER rp[3];
    ZERO(rp);
    rp[0].ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS; rp[0].Constants.Num32BitValues = 1;
    rp[1].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
    rp[1].DescriptorTable.NumDescriptorRanges = 1; rp[1].DescriptorTable.pDescriptorRanges = &ranges[0];
    rp[2].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
    rp[2].DescriptorTable.NumDescriptorRanges = 1; rp[2].DescriptorTable.pDescriptorRanges = &ranges[1];
    D3D12_ROOT_SIGNATURE_DESC rsd;
    ZERO(rsd);
    rsd.NumParameters = 3; rsd.pParameters = rp;
    ID3DBlob *rsb = NULL, *err = NULL, *csb = NULL;
    D3D12SerializeRootSignature(&rsd, D3D_ROOT_SIGNATURE_VERSION_1, &rsb, &err);
    ID3D12RootSignature *sig = NULL;
    if (rsb) ID3D12Device_CreateRootSignature(dev, 0, ID3D10Blob_GetBufferPointer(rsb), ID3D10Blob_GetBufferSize(rsb),
                                              &IID_ID3D12RootSignature, (void **)&sig);
    D3DCompile(hlsl, sizeof(hlsl) - 1, "cost", NULL, NULL, "cs", "cs_5_0", 0, 0, &csb, &err);
    D3D12_COMPUTE_PIPELINE_STATE_DESC cd;
    ZERO(cd);
    cd.pRootSignature = sig;
    if (csb) { cd.CS.pShaderBytecode = ID3D10Blob_GetBufferPointer(csb); cd.CS.BytecodeLength = ID3D10Blob_GetBufferSize(csb); }
    ID3D12PipelineState *pso = NULL;
    ID3D12Device_CreateComputePipelineState(dev, &cd, &IID_ID3D12PipelineState, (void **)&pso);
    check(sig && pso, "root signature and pipeline");
    if (!sig || !pso) ExitProcess(1);

    ID3D12Resource *ub = buffer(D3D12_HEAP_TYPE_DEFAULT, 64 * 4 * 64, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                                D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    ID3D12Resource *up = buffer(D3D12_HEAP_TYPE_UPLOAD, 65536, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_GENERIC_READ);
    UINT inc = ID3D12Device_GetDescriptorHandleIncrementSize(dev, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
    ID3D12DescriptorHeap *cpu_heap = heap(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, 1024, 0);
    ID3D12DescriptorHeap *gpu_heap = heap(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, 65536, 1);
    D3D12_CPU_DESCRIPTOR_HANDLE cpu0 = ID3D12DescriptorHeap_GetCPUDescriptorHandleForHeapStart(cpu_heap);
    D3D12_CPU_DESCRIPTOR_HANDLE gcpu0 = ID3D12DescriptorHeap_GetCPUDescriptorHandleForHeapStart(gpu_heap);
    D3D12_GPU_DESCRIPTOR_HANDLE ggpu0 = ID3D12DescriptorHeap_GetGPUDescriptorHandleForHeapStart(gpu_heap);

    D3D12_SHADER_RESOURCE_VIEW_DESC srv;
    ZERO(srv);
    srv.Format = DXGI_FORMAT_R32_UINT; srv.ViewDimension = D3D12_SRV_DIMENSION_BUFFER;
    srv.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING; srv.Buffer.NumElements = 16;
    D3D12_UNORDERED_ACCESS_VIEW_DESC uav;
    ZERO(uav);
    uav.Format = DXGI_FORMAT_UNKNOWN; uav.ViewDimension = D3D12_UAV_DIMENSION_BUFFER;
    uav.Buffer.NumElements = 64 * 64; uav.Buffer.StructureByteStride = 4;
    D3D12_CONSTANT_BUFFER_VIEW_DESC cbv;
    cbv.BufferLocation = ID3D12Resource_GetGPUVirtualAddress(up); cbv.SizeInBytes = 256;

    if (one_by_one == 4) {
        static ID3D12GraphicsCommandList *ls[1000];
        static double tc[1000], tr[1000];
        int n = one_n > 1000 ? 1000 : one_n;
        for (int i = 0; i < n; i++) {
            double t = now_ms();
            ID3D12Device_CreateCommandList(dev, 0, D3D12_COMMAND_LIST_TYPE_DIRECT, alloc[1], NULL,
                                           &IID_ID3D12GraphicsCommandList, (void **)&ls[i]);
            tc[i] = now_ms() - t;
            if (ls[i]) ID3D12GraphicsCommandList_Close(ls[i]);
        }
        for (int i = 0; i < n; i++) {
            double t = now_ms();
            if (ls[i]) ID3D12GraphicsCommandList_Release(ls[i]);
            tr[i] = now_ms() - t;
        }
        for (int k = 0; k < 2; k++) {
            double *v = k ? tr : tc;
            int bins[8] = { 0 }; /* <0.1, <0.25, <0.5, <0.75, <1, <1.25, <1.5, more (ms) */
            double sum = 0;
            for (int i = 0; i < n; i++) {
                double x = v[i]; sum += x;
                bins[x < 0.1 ? 0 : x < 0.25 ? 1 : x < 0.5 ? 2 : x < 0.75 ? 3 : x < 1 ? 4 : x < 1.25 ? 5 : x < 1.5 ? 6 : 7]++;
            }
            char a[32];
            say("%s: mean %s ms; <0.1 %d, <0.25 %d, <0.5 %d, <0.75 %d, <1 %d, <1.25 %d, <1.5 %d, more %d",
                k ? "Release (direct list)" : "CreateCommandList (direct)", fmt2(sum / n, a),
                bins[0], bins[1], bins[2], bins[3], bins[4], bins[5], bins[6], bins[7]);
        }
        say("DONE %d failed", failures);
        CloseHandle(out_file);
        ExitProcess(failures);
    }

    if (one_by_one) {
        char a[32];
        double t = now_ms();
        for (int i = 0; i < 256 * 100; i++) SwitchToThread();
        say("INFO 256 SwitchToThread calls (the UMD's spin before it sleeps 1 ms): %s us", fmt2((now_ms() - t) * 1000.0 / 100, a));
        Sleep(5000); /* time for a host-side change to the new render server */
        for (int i = 0; i < one_n; i++) {
            if (one_by_one != 3) Sleep(20);
            t = now_ms();
            if (one_by_one != 2) {
                ID3D12GraphicsCommandList *l = NULL;
                ID3D12Device_CreateCommandList(dev, 0, D3D12_COMMAND_LIST_TYPE_DIRECT, alloc[1], NULL,
                                               &IID_ID3D12GraphicsCommandList, (void **)&l);
                t = now_ms() - t;
                if (l) { ID3D12GraphicsCommandList_Close(l); ID3D12GraphicsCommandList_Release(l); }
            } else {
                ID3D12Resource *r = buffer(D3D12_HEAP_TYPE_UPLOAD, 65536, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_GENERIC_READ);
                t = now_ms() - t;
                if (r) ID3D12Resource_Release(r);
            }
            if (one_by_one != 3 || i % 1000 == 0)
                say("%s %d: %s ms", one_by_one != 2 ? "CreateCommandList" : "upload buffer", i, fmt2(t, a));
        }
        say("DONE %d failed", failures);
        CloseHandle(out_file);
        ExitProcess(failures);
    }

    say("INFO each line: microseconds per call, of wall time and of this thread's CPU time");

    /* ---- calls on the device and objects ---- */
    begin();
    for (int i = 0; i < N_CALLS; i++) {
        D3D12_CPU_DESCRIPTOR_HANDLE h = { cpu0.ptr + (SIZE_T)(i % 1024) * inc };
        ID3D12Device_CreateShaderResourceView(dev, up, &srv, h);
    }
    end("CreateShaderResourceView (buffer, CPU heap)", N_CALLS);

    begin();
    for (int i = 0; i < N_CALLS; i++) {
        D3D12_CPU_DESCRIPTOR_HANDLE h = { cpu0.ptr + (SIZE_T)(i % 1024) * inc };
        ID3D12Device_CreateConstantBufferView(dev, &cbv, h);
    }
    end("CreateConstantBufferView (CPU heap)", N_CALLS);

    begin();
    for (int i = 0; i < N_CALLS; i++) {
        D3D12_CPU_DESCRIPTOR_HANDLE h = { gcpu0.ptr + (SIZE_T)(i % 65536) * inc };
        ID3D12Device_CreateUnorderedAccessView(dev, ub, NULL, &uav, h);
    }
    end("CreateUnorderedAccessView (shader-visible heap)", N_CALLS);

    begin();
    for (int i = 0; i < N_CALLS; i++) {
        D3D12_CPU_DESCRIPTOR_HANDLE d = { gcpu0.ptr + (SIZE_T)(i % 65536) * inc };
        D3D12_CPU_DESCRIPTOR_HANDLE s = { cpu0.ptr + (SIZE_T)(i % 1024) * inc };
        ID3D12Device_CopyDescriptorsSimple(dev, 1, d, s, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
    }
    end("CopyDescriptorsSimple (1 descriptor)", N_CALLS);

    begin();
    for (int i = 0; i < N_CALLS; i++) {
        D3D12_CPU_DESCRIPTOR_HANDLE d = { gcpu0.ptr + (SIZE_T)((i * 8) % 65528) * inc };
        ID3D12Device_CopyDescriptorsSimple(dev, 8, d, cpu0, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
    }
    end("CopyDescriptorsSimple (8 descriptors)", N_CALLS);

    begin();
    UINT64 acc = 0;
    for (int i = 0; i < N_CALLS; i++) acc += ID3D12Resource_GetGPUVirtualAddress(up);
    end("ID3D12Resource::GetGPUVirtualAddress", N_CALLS);

    begin();
    for (int i = 0; i < N_CALLS; i++) acc += ID3D12Fence_GetCompletedValue(fence);
    end("ID3D12Fence::GetCompletedValue", N_CALLS);

    begin();
    for (int i = 0; i < N_CALLS; i++) {
        void *p = NULL;
        D3D12_RANGE none = { 0, 0 };
        ID3D12Resource_Map(up, 0, &none, &p);
        ID3D12Resource_Unmap(up, 0, NULL);
    }
    end("Map + Unmap (upload buffer)", N_CALLS);

    begin();
    for (int i = 0; i < N_SLOW; i++) {
        ID3D12Resource *r = buffer(D3D12_HEAP_TYPE_DEFAULT, 65536, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
        if (r) ID3D12Resource_Release(r);
    }
    end("CreateCommittedResource (64 KiB buffer) + Release", N_SLOW);

    begin();
    for (int i = 0; i < N_SLOW; i++) {
        ID3D12Resource *r = buffer(D3D12_HEAP_TYPE_UPLOAD, 65536, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_GENERIC_READ);
        if (r) ID3D12Resource_Release(r);
    }
    end("CreateCommittedResource (64 KiB upload buffer) + Release", N_SLOW);

    begin();
    for (int i = 0; i < N_SLOW; i++) {
        ID3D12GraphicsCommandList *l = NULL;
        ID3D12Device_CreateCommandList(dev, 0, D3D12_COMMAND_LIST_TYPE_DIRECT, alloc[1], NULL,
                                       &IID_ID3D12GraphicsCommandList, (void **)&l);
        if (l) { ID3D12GraphicsCommandList_Close(l); ID3D12GraphicsCommandList_Release(l); }
    }
    end("CreateCommandList (direct) + Close + Release", N_SLOW);

    {
        ID3D12CommandAllocator *ca = NULL;
        ID3D12Device_CreateCommandAllocator(dev, D3D12_COMMAND_LIST_TYPE_COMPUTE, &IID_ID3D12CommandAllocator, (void **)&ca);
        begin();
        for (int i = 0; i < N_SLOW; i++) {
            ID3D12GraphicsCommandList *l = NULL;
            ID3D12Device_CreateCommandList(dev, 0, D3D12_COMMAND_LIST_TYPE_COMPUTE, ca, NULL,
                                           &IID_ID3D12GraphicsCommandList, (void **)&l);
            if (l) { ID3D12GraphicsCommandList_Close(l); ID3D12GraphicsCommandList_Release(l); }
        }
        end("CreateCommandList (compute) + Close + Release", N_SLOW);
        if (ca) ID3D12CommandAllocator_Release(ca);
    }

    begin();
    for (int i = 0; i < N_SLOW; i++) {
        ID3D12CommandAllocator *ca = NULL;
        ID3D12Device_CreateCommandAllocator(dev, D3D12_COMMAND_LIST_TYPE_DIRECT, &IID_ID3D12CommandAllocator, (void **)&ca);
        if (ca) ID3D12CommandAllocator_Release(ca);
    }
    end("CreateCommandAllocator (direct) + Release", N_SLOW);

    begin();
    for (int i = 0; i < N_SLOW; i++) {
        ID3D12Fence *f = NULL;
        ID3D12Device_CreateFence(dev, 0, D3D12_FENCE_FLAG_NONE, &IID_ID3D12Fence, (void **)&f);
        if (f) ID3D12Fence_Release(f);
    }
    end("CreateFence + Release", N_SLOW);

    begin();
    for (int i = 0; i < N_SLOW; i++) {
        ID3D12DescriptorHeap *h = heap(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, 256, 0);
        if (h) ID3D12DescriptorHeap_Release(h);
    }
    end("CreateDescriptorHeap (256, CPU) + Release", N_SLOW);

    begin();
    for (int i = 0; i < N_SLOW; i++) {
        ID3D12PipelineState *ps = NULL;
        ID3D12Device_CreateComputePipelineState(dev, &cd, &IID_ID3D12PipelineState, (void **)&ps);
        if (ps) ID3D12PipelineState_Release(ps);
    }
    end("CreateComputePipelineState (same desc again) + Release", N_SLOW);

    /* ---- recording ---- */
    ID3D12CommandAllocator_Reset(alloc[0]);
    ID3D12GraphicsCommandList_Reset(list, alloc[0], pso);
    ID3D12GraphicsCommandList_SetDescriptorHeaps(list, 1, &gpu_heap);
    ID3D12GraphicsCommandList_SetComputeRootSignature(list, sig);

    begin();
    for (int i = 0; i < N_CALLS; i++) ID3D12GraphicsCommandList_SetComputeRoot32BitConstant(list, 0, i, 0);
    end("SetComputeRoot32BitConstant", N_CALLS);

    begin();
    for (int i = 0; i < N_CALLS; i++) {
        D3D12_GPU_DESCRIPTOR_HANDLE h = { ggpu0.ptr + (UINT64)(i % 64) * inc };
        ID3D12GraphicsCommandList_SetComputeRootDescriptorTable(list, 1, h);
    }
    end("SetComputeRootDescriptorTable", N_CALLS);

    begin();
    for (int i = 0; i < N_CALLS; i++) ID3D12GraphicsCommandList_SetPipelineState(list, pso);
    end("SetPipelineState", N_CALLS);

    begin();
    for (int i = 0; i < N_CALLS; i++) ID3D12GraphicsCommandList_SetComputeRootSignature(list, sig);
    end("SetComputeRootSignature", N_CALLS);

    begin();
    for (int i = 0; i < N_CALLS; i++) ID3D12GraphicsCommandList_SetDescriptorHeaps(list, 1, &gpu_heap);
    end("SetDescriptorHeaps", N_CALLS);

    D3D12_GPU_DESCRIPTOR_HANDLE t0 = { ggpu0.ptr + 64 * (UINT64)inc };
    ID3D12Device_CreateShaderResourceView(dev, up, &srv, (D3D12_CPU_DESCRIPTOR_HANDLE){ gcpu0.ptr + 64 * (SIZE_T)inc });
    ID3D12GraphicsCommandList_SetComputeRootDescriptorTable(list, 2, t0);
    ID3D12GraphicsCommandList_SetComputeRootDescriptorTable(list, 1, ggpu0);
    begin();
    for (int i = 0; i < N_CALLS; i++) ID3D12GraphicsCommandList_Dispatch(list, 1, 1, 1);
    end("Dispatch", N_CALLS);

    D3D12_RESOURCE_BARRIER b;
    ZERO(b);
    b.Type = D3D12_RESOURCE_BARRIER_TYPE_UAV; b.UAV.pResource = ub;
    begin();
    for (int i = 0; i < N_CALLS; i++) ID3D12GraphicsCommandList_ResourceBarrier(list, 1, &b);
    end("ResourceBarrier (UAV)", N_CALLS);

    begin();
    hr = ID3D12GraphicsCommandList_Close(list);
    end("Close (list of 160000 calls)", 1);
    check(SUCCEEDED(hr), "the long list closes");

    begin();
    ID3D12CommandQueue_ExecuteCommandLists(q, 1, (ID3D12CommandList **)&list);
    end("ExecuteCommandLists (that list)", 1);
    begin();
    wait_idle();
    end("Signal + wait until the GPU has run it", 1);

    /* ---- small submissions: the round trip ---- */
    begin();
    for (int i = 0; i < N_SLOW; i++) {
        ID3D12CommandAllocator_Reset(alloc[0]);
        ID3D12GraphicsCommandList_Reset(list, alloc[0], NULL);
        ID3D12GraphicsCommandList_Close(list);
    }
    end("allocator Reset + list Reset + Close (empty)", N_SLOW);

    begin();
    for (int i = 0; i < N_SLOW; i++) {
        ID3D12CommandAllocator_Reset(alloc[0]);
        ID3D12GraphicsCommandList_Reset(list, alloc[0], NULL);
        ID3D12GraphicsCommandList_Close(list);
        ID3D12CommandQueue_ExecuteCommandLists(q, 1, (ID3D12CommandList **)&list);
        wait_idle();
    }
    end("empty list: Reset, Close, Execute, Signal, wait for it", N_SLOW);

    begin();
    for (int i = 0; i < N_SLOW; i++) ID3D12CommandQueue_Signal(q, fence, ++fence_value);
    end("ID3D12CommandQueue::Signal", N_SLOW);
    wait_idle();

    /* ---- frames: many small dispatches, two allocators in flight ---- */
    double rec_cpu = 0, rec_wall = 0, sub_wall = 0, wait_wall = 0;
    UINT64 done_at[2] = { 0, 0 };
    double f0 = now_ms();
    for (int f = 0; f < FRAMES; f++) {
        int a = f & 1;
        double w0 = now_ms();
        if (ID3D12Fence_GetCompletedValue(fence) < done_at[a]) {
            ID3D12Fence_SetEventOnCompletion(fence, done_at[a], event);
            WaitForSingleObject(event, 10000);
        }
        double w1 = now_ms();
        wait_wall += w1 - w0;
        double c0 = cpu_ms();
        ID3D12CommandAllocator_Reset(alloc[a]);
        ID3D12GraphicsCommandList_Reset(list, alloc[a], pso);
        ID3D12GraphicsCommandList_SetDescriptorHeaps(list, 1, &gpu_heap);
        ID3D12GraphicsCommandList_SetComputeRootSignature(list, sig);
        ID3D12GraphicsCommandList_SetComputeRootDescriptorTable(list, 2, t0);
        for (int i = 0; i < FRAME_DISPATCHES; i++) {
            D3D12_GPU_DESCRIPTOR_HANDLE h = { ggpu0.ptr + (UINT64)(i % 64) * inc };
            ID3D12GraphicsCommandList_SetComputeRoot32BitConstant(list, 0, i, 0);
            ID3D12GraphicsCommandList_SetComputeRootDescriptorTable(list, 1, h);
            ID3D12GraphicsCommandList_Dispatch(list, 1, 1, 1);
            if ((i & 15) == 15) ID3D12GraphicsCommandList_ResourceBarrier(list, 1, &b);
        }
        ID3D12GraphicsCommandList_Close(list);
        double w2 = now_ms();
        rec_wall += w2 - w1;
        rec_cpu += cpu_ms() - c0;
        ID3D12CommandQueue_ExecuteCommandLists(q, 1, (ID3D12CommandList **)&list);
        done_at[a] = ++fence_value;
        ID3D12CommandQueue_Signal(q, fence, done_at[a]);
        sub_wall += now_ms() - w2;
    }
    double ftot = now_ms() - f0;
    wait_idle();
    {
        char a[32], b2[32], c[32], d[32], e[32];
        say("INFO frames of %d dispatches (%d calls each): %s ms a frame; recording %s ms wall, %s ms CPU; "
            "submitting %s ms; waiting for the GPU %s ms",
            FRAME_DISPATCHES, FRAME_DISPATCHES * 3 + FRAME_DISPATCHES / 16 + 6, fmt2(ftot / FRAMES, a),
            fmt2(rec_wall / FRAMES, b2), fmt2(rec_cpu / FRAMES, c), fmt2(sub_wall / FRAMES, d), fmt2(wait_wall / FRAMES, e));
    }

    HRESULT removed = ID3D12Device_GetDeviceRemovedReason(dev);
    check(SUCCEEDED(removed), "device still there at the end");
    say("INFO %d", (int)(acc & 1));
    say("DONE %d failed", failures);
    CloseHandle(out_file);
    ExitProcess(failures);
}

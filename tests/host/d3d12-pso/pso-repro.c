/* Build compute pipelines from DXIL + root signature files through host
 * vkd3d-proton, the way Neptune's async PSO workers do: N threads at once. */
#define COBJMACROS
#define INITGUID
#include <vkd3d_windows.h>
#include <vkd3d_d3d12.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>

static ID3D12Device *dev;
static char **files; static int nfiles; static int next;
static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;

static void *slurp(const char *p, size_t *n)
{
    FILE *f = fopen(p, "rb"); if (!f) { perror(p); exit(1); }
    fseek(f, 0, SEEK_END); *n = ftell(f); rewind(f);
    void *b = malloc(*n); if (fread(b, 1, *n, f) != *n) exit(1); fclose(f); return b;
}

static void *worker(void *arg)
{
    for (;;) {
        pthread_mutex_lock(&lock); int i = next; next += 2; pthread_mutex_unlock(&lock);
        if (i + 1 >= nfiles) return NULL;
        size_t ns, nr; void *cs = slurp(files[i], &ns), *rs = slurp(files[i + 1], &nr);
        ID3D12RootSignature *sig = NULL; ID3D12PipelineState *pso = NULL;
        HRESULT hr = ID3D12Device_CreateRootSignature(dev, 0, rs, nr, &IID_ID3D12RootSignature, (void **)&sig);
        if (SUCCEEDED(hr)) {
            D3D12_COMPUTE_PIPELINE_STATE_DESC d = { 0 };
            d.pRootSignature = sig; d.CS.pShaderBytecode = cs; d.CS.BytecodeLength = ns;
            fprintf(stderr, "start %s\n", files[i]);
            hr = ID3D12Device_CreateComputePipelineState(dev, &d, &IID_ID3D12PipelineState, (void **)&pso);
        }
        printf("%s %s 0x%08x\n", SUCCEEDED(hr) ? "ok  " : "FAIL", files[i], (unsigned)hr); fflush(stdout);
        if (pso) ID3D12PipelineState_Release(pso);
        if (sig) ID3D12RootSignature_Release(sig);
        free(cs); free(rs);
    }
}

int main(int argc, char **argv)
{
    int threads = atoi(argv[1]); files = argv + 2; nfiles = argc - 2;
    HRESULT hr = D3D12CreateDevice(NULL, D3D_FEATURE_LEVEL_11_0, &IID_ID3D12Device, (void **)&dev);
    if (FAILED(hr)) { printf("D3D12CreateDevice 0x%08x\n", (unsigned)hr); return 1; }
    pthread_t t[64];
    for (int i = 0; i < threads; i++) pthread_create(&t[i], NULL, worker, NULL);
    for (int i = 0; i < threads; i++) pthread_join(t[i], NULL);
    puts("done"); return 0;
}

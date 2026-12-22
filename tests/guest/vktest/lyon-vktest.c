/* lyon-vktest: checks Vulkan (Venus) in a lyon-vgpu guest.
 *
 * Through the system's Vulkan loader (vulkan-1.dll), on the first GPU that
 * isn't a CPU:
 *   - the instance, the devices (driver, API version, memory, the features
 *     and extensions games and DXVK look for);
 *   - drawing: a gradient into a 256x256 image, read back and compared pixel
 *     by pixel with what it must be (the same check as lyon-d3dtest's);
 *   - the instanced scene (4096 quads), read back;
 *   - compute: a shader writes 1M integers, all read back and checked;
 *   - presenting: a 1280x720 window with a FIFO swapchain, the scene for 4 s,
 *     with the frame rate and the spread of frame times;
 *   - throughput: the scene drawn offscreen as fast as it goes, then read
 *     back.
 * Results go to the file named on the command line (default
 * C:\lyon\vktest.txt). Exit code: the number of failed checks.
 *
 * Built on the host without a C runtime: scripts/build-vktest.sh (clang,
 * lld-link, Wine's headers, DXVK's Vulkan headers, glslangValidator). */

#define WIN32_LEAN_AND_MEAN
#define VK_NO_PROTOTYPES
#define VK_USE_PLATFORM_WIN32_KHR
#include <windows.h>
#include <vulkan/vulkan.h>

#include "../common/lyon-test.h"

/* SPIR-V, compiled from shaders/ by the build */
#include "full_vert.h"
#include "full_frag.h"
#include "scene_vert.h"
#include "scene_frag.h"
#include "squares_comp.h"
#include "mips_comp.h"

/* ---- the functions, from the loader ------------------------------- */

#define VK_GLOBAL(X) X(vkCreateInstance) X(vkEnumerateInstanceVersion) X(vkEnumerateInstanceExtensionProperties)

#define VK_INSTANCE(X) \
    X(vkDestroyInstance) X(vkEnumeratePhysicalDevices) X(vkGetPhysicalDeviceProperties2) \
    X(vkGetPhysicalDeviceFeatures2) X(vkGetPhysicalDeviceMemoryProperties) \
    X(vkGetPhysicalDeviceQueueFamilyProperties) X(vkEnumerateDeviceExtensionProperties) X(vkCreateDevice) \
    X(vkGetDeviceProcAddr) X(vkCreateWin32SurfaceKHR) X(vkDestroySurfaceKHR) \
    X(vkGetPhysicalDeviceSurfaceSupportKHR) X(vkGetPhysicalDeviceSurfaceCapabilitiesKHR) \
    X(vkGetPhysicalDeviceSurfaceFormatsKHR) X(vkGetPhysicalDeviceSurfacePresentModesKHR)

#define VK_DEVICE(X) \
    X(vkDestroyDevice) X(vkGetDeviceQueue) X(vkCreateCommandPool) X(vkDestroyCommandPool) \
    X(vkAllocateCommandBuffers) X(vkBeginCommandBuffer) X(vkEndCommandBuffer) X(vkQueueSubmit) \
    X(vkQueueWaitIdle) X(vkDeviceWaitIdle) X(vkCreateFence) X(vkDestroyFence) X(vkWaitForFences) \
    X(vkResetFences) X(vkGetFenceStatus) X(vkCreateSemaphore) X(vkDestroySemaphore) X(vkCreateBuffer) X(vkDestroyBuffer) \
    X(vkGetBufferMemoryRequirements) X(vkAllocateMemory) X(vkFreeMemory) X(vkBindBufferMemory) \
    X(vkMapMemory) X(vkUnmapMemory) X(vkCreateImage) X(vkDestroyImage) X(vkGetImageMemoryRequirements) \
    X(vkBindImageMemory) X(vkCreateImageView) X(vkDestroyImageView) X(vkCreateShaderModule) \
    X(vkDestroyShaderModule) X(vkCreatePipelineLayout) X(vkDestroyPipelineLayout) \
    X(vkCreateGraphicsPipelines) X(vkCreateComputePipelines) X(vkDestroyPipeline) \
    X(vkCreateDescriptorSetLayout) X(vkDestroyDescriptorSetLayout) X(vkCreateDescriptorPool) \
    X(vkDestroyDescriptorPool) X(vkAllocateDescriptorSets) X(vkUpdateDescriptorSets) X(vkCmdBindPipeline) \
    X(vkCmdBindDescriptorSets) X(vkCmdDispatch) X(vkCmdCopyBuffer) X(vkCmdFillBuffer) X(vkCmdCopyImageToBuffer) X(vkCmdCopyBufferToImage) X(vkCreateSampler) X(vkDestroySampler) \
    X(vkCmdPipelineBarrier) X(vkCmdBeginRendering) X(vkCmdEndRendering) X(vkCmdSetViewport) \
    X(vkCmdSetScissor) X(vkCmdDraw) X(vkCmdPushConstants) X(vkResetCommandBuffer) \
    X(vkCreateSwapchainKHR) X(vkDestroySwapchainKHR) X(vkGetSwapchainImagesKHR) X(vkAcquireNextImageKHR) \
    X(vkQueuePresentKHR)

#define DECLARE(f) static PFN_##f f;
VK_GLOBAL(DECLARE)
VK_INSTANCE(DECLARE)
VK_DEVICE(DECLARE)
static PFN_vkGetInstanceProcAddr vkGetInstanceProcAddr;

/* Loads a list; the name of the first missing one, or NULL. */
#define LOAD_I(f) if (!(f = (PFN_##f)vkGetInstanceProcAddr(inst, #f)) && !missing) missing = #f;
#define LOAD_D(f) if (!(f = (PFN_##f)vkGetDeviceProcAddr(dev, #f)) && !missing) missing = #f;

/* ---- state ---------------------------------------------------------- */

static VkInstance inst;
static VkPhysicalDevice gpu;
static VkDevice dev;
static VkQueue queue;
static uint32_t qfamily;
static VkCommandPool pool;
static VkPhysicalDeviceMemoryProperties memprops;

/* Big enough for any driver's list; static, as the stack has no probes. */
static VkExtensionProperties exts[1024];
static uint32_t n_exts;

static const char *vk_result(VkResult r)
{
    static char buf[16];
    switch (r) {
    case VK_SUCCESS: return "VK_SUCCESS";
    case VK_SUBOPTIMAL_KHR: return "VK_SUBOPTIMAL_KHR";
    case VK_ERROR_OUT_OF_HOST_MEMORY: return "VK_ERROR_OUT_OF_HOST_MEMORY";
    case VK_ERROR_OUT_OF_DEVICE_MEMORY: return "VK_ERROR_OUT_OF_DEVICE_MEMORY";
    case VK_ERROR_INITIALIZATION_FAILED: return "VK_ERROR_INITIALIZATION_FAILED";
    case VK_ERROR_DEVICE_LOST: return "VK_ERROR_DEVICE_LOST";
    case VK_ERROR_EXTENSION_NOT_PRESENT: return "VK_ERROR_EXTENSION_NOT_PRESENT";
    case VK_ERROR_FEATURE_NOT_PRESENT: return "VK_ERROR_FEATURE_NOT_PRESENT";
    case VK_ERROR_INCOMPATIBLE_DRIVER: return "VK_ERROR_INCOMPATIBLE_DRIVER";
    case VK_ERROR_SURFACE_LOST_KHR: return "VK_ERROR_SURFACE_LOST_KHR";
    case VK_ERROR_OUT_OF_DATE_KHR: return "VK_ERROR_OUT_OF_DATE_KHR";
    case VK_ERROR_NATIVE_WINDOW_IN_USE_KHR: return "VK_ERROR_NATIVE_WINDOW_IN_USE_KHR";
    default: wsprintfA(buf, "%d", (int)r); return buf;
    }
}

static int same(const char *a, const char *b)
{
    while (*a && *a == *b) a++, b++;
    return *a == *b;
}

static int has_ext(const char *name)
{
    for (uint32_t i = 0; i < n_exts; i++)
        if (same(exts[i].extensionName, name)) return 1;
    return 0;
}

static uint32_t memory_type(uint32_t bits, VkMemoryPropertyFlags want)
{
    for (uint32_t i = 0; i < memprops.memoryTypeCount; i++)
        if ((bits & (1u << i)) && (memprops.memoryTypes[i].propertyFlags & want) == want) return i;
    return ~0u;
}

static VkBuffer make_buffer(VkDeviceSize size, VkBufferUsageFlags usage, VkMemoryPropertyFlags props,
                            VkDeviceMemory *mem)
{
    VkBufferCreateInfo bi = { VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO };
    bi.size = size; bi.usage = usage; bi.sharingMode = VK_SHARING_MODE_EXCLUSIVE;
    VkBuffer b = VK_NULL_HANDLE;
    if (vkCreateBuffer(dev, &bi, NULL, &b) != VK_SUCCESS) return VK_NULL_HANDLE;
    VkMemoryRequirements req;
    vkGetBufferMemoryRequirements(dev, b, &req);
    VkMemoryAllocateInfo ai = { VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO };
    ai.allocationSize = req.size; ai.memoryTypeIndex = memory_type(req.memoryTypeBits, props);
    if (ai.memoryTypeIndex == ~0u || vkAllocateMemory(dev, &ai, NULL, mem) != VK_SUCCESS) {
        vkDestroyBuffer(dev, b, NULL);
        return VK_NULL_HANDLE;
    }
    vkBindBufferMemory(dev, b, *mem, 0);
    return b;
}

struct target { VkImage image; VkDeviceMemory mem; VkImageView view; uint32_t w, h; };

static int make_target(struct target *t, uint32_t w, uint32_t h, VkFormat f)
{
    VkImageCreateInfo ii = { VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO };
    ii.imageType = VK_IMAGE_TYPE_2D; ii.format = f; ii.extent.width = w; ii.extent.height = h;
    ii.extent.depth = 1; ii.mipLevels = 1; ii.arrayLayers = 1; ii.samples = VK_SAMPLE_COUNT_1_BIT;
    ii.tiling = VK_IMAGE_TILING_OPTIMAL;
    ii.usage = VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT;
    ii.initialLayout = VK_IMAGE_LAYOUT_UNDEFINED;
    if (vkCreateImage(dev, &ii, NULL, &t->image) != VK_SUCCESS) return 0;
    VkMemoryRequirements req;
    vkGetImageMemoryRequirements(dev, t->image, &req);
    VkMemoryAllocateInfo ai = { VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO };
    ai.allocationSize = req.size;
    ai.memoryTypeIndex = memory_type(req.memoryTypeBits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT);
    if (ai.memoryTypeIndex == ~0u || vkAllocateMemory(dev, &ai, NULL, &t->mem) != VK_SUCCESS) return 0;
    vkBindImageMemory(dev, t->image, t->mem, 0);
    VkImageViewCreateInfo vi = { VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO };
    vi.image = t->image; vi.viewType = VK_IMAGE_VIEW_TYPE_2D; vi.format = f;
    vi.subresourceRange.aspectMask = VK_IMAGE_ASPECT_COLOR_BIT;
    vi.subresourceRange.levelCount = 1; vi.subresourceRange.layerCount = 1;
    t->w = w; t->h = h;
    return vkCreateImageView(dev, &vi, NULL, &t->view) == VK_SUCCESS;
}

static void free_target(struct target *t)
{
    vkDestroyImageView(dev, t->view, NULL);
    vkDestroyImage(dev, t->image, NULL);
    vkFreeMemory(dev, t->mem, NULL);
}

static void layout(VkCommandBuffer cb, VkImage img, VkImageLayout from, VkImageLayout to,
                   VkPipelineStageFlags src, VkAccessFlags src_access, VkPipelineStageFlags dst, VkAccessFlags dst_access)
{
    VkImageMemoryBarrier b = { VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER };
    b.oldLayout = from; b.newLayout = to; b.srcAccessMask = src_access; b.dstAccessMask = dst_access;
    b.srcQueueFamilyIndex = b.dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED;
    b.image = img; b.subresourceRange.aspectMask = VK_IMAGE_ASPECT_COLOR_BIT;
    b.subresourceRange.levelCount = 1; b.subresourceRange.layerCount = 1;
    vkCmdPipelineBarrier(cb, src, dst, 0, 0, NULL, 0, NULL, 1, &b);
}

static VkCommandBuffer command_buffer(void)
{
    VkCommandBufferAllocateInfo ai = { VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO };
    ai.commandPool = pool; ai.level = VK_COMMAND_BUFFER_LEVEL_PRIMARY; ai.commandBufferCount = 1;
    VkCommandBuffer cb = VK_NULL_HANDLE;
    vkAllocateCommandBuffers(dev, &ai, &cb);
    return cb;
}

static void begin(VkCommandBuffer cb)
{
    VkCommandBufferBeginInfo bi = { VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO };
    bi.flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT;
    vkResetCommandBuffer(cb, 0);
    vkBeginCommandBuffer(cb, &bi);
}

/* No wait here is unbounded: a GPU that never answers is a result. */
#define WAIT_NS 5000000000ull

/* Waits for a fence; on a timeout, says what was being waited for. */
static int gpu_stuck;

static VkResult wait_fence(VkFence f, const char *what)
{
    VkResult r = vkWaitForFences(dev, 1, &f, VK_TRUE, WAIT_NS);
    if (r != VK_SUCCESS) gpu_stuck = 1;
    if (r != VK_SUCCESS)
        say("INFO waiting for %s: %s (fence status now %s)", what, vk_result(r), vk_result(vkGetFenceStatus(dev, f)));
    return r;
}

static VkFence one_shot_fence;

static VkResult submit_wait(VkCommandBuffer cb)
{
    vkEndCommandBuffer(cb);
    VkSubmitInfo si = { VK_STRUCTURE_TYPE_SUBMIT_INFO };
    si.commandBufferCount = 1; si.pCommandBuffers = &cb;
    vkResetFences(dev, 1, &one_shot_fence);
    VkResult r = vkQueueSubmit(queue, 1, &si, one_shot_fence);
    if (r != VK_SUCCESS) {
        say("INFO vkQueueSubmit: %s", vk_result(r));
        return r;
    }
    r = wait_fence(one_shot_fence, "a one-off submission");
    if (r != VK_SUCCESS) {
        /* still pending: it can't be reset, so take a new one */
        VkFenceCreateInfo fi = { VK_STRUCTURE_TYPE_FENCE_CREATE_INFO };
        vkCreateFence(dev, &fi, NULL, &one_shot_fence);
    }
    return r;
}

static VkShaderModule shader(const uint32_t *code, size_t size)
{
    VkShaderModuleCreateInfo ci = { VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO };
    ci.codeSize = size; ci.pCode = code;
    VkShaderModule m = VK_NULL_HANDLE;
    vkCreateShaderModule(dev, &ci, NULL, &m);
    return m;
}

struct consts { float t, aspect; };

/* A pipeline for dynamic rendering into one colour format, viewport and
 * scissor dynamic, no culling. */
static VkPipeline graphics_pipeline(VkPipelineLayout pl, VkShaderModule vs, VkShaderModule fs, VkFormat format)
{
    VkPipelineShaderStageCreateInfo st[2] = { { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO },
                                              { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO } };
    st[0].stage = VK_SHADER_STAGE_VERTEX_BIT; st[0].module = vs; st[0].pName = "main";
    st[1].stage = VK_SHADER_STAGE_FRAGMENT_BIT; st[1].module = fs; st[1].pName = "main";
    VkPipelineVertexInputStateCreateInfo vin = { VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO };
    VkPipelineInputAssemblyStateCreateInfo ia = { VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO };
    ia.topology = VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST;
    VkPipelineViewportStateCreateInfo vp = { VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO };
    vp.viewportCount = 1; vp.scissorCount = 1;
    VkPipelineRasterizationStateCreateInfo rs = { VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO };
    rs.polygonMode = VK_POLYGON_MODE_FILL; rs.cullMode = VK_CULL_MODE_NONE; rs.lineWidth = 1.0f;
    VkPipelineMultisampleStateCreateInfo ms = { VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO };
    ms.rasterizationSamples = VK_SAMPLE_COUNT_1_BIT;
    VkPipelineColorBlendAttachmentState att;
    ZERO(att);
    att.colorWriteMask = 0xf;
    VkPipelineColorBlendStateCreateInfo cbs = { VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO };
    cbs.attachmentCount = 1; cbs.pAttachments = &att;
    VkDynamicState dyn[2] = { VK_DYNAMIC_STATE_VIEWPORT, VK_DYNAMIC_STATE_SCISSOR };
    VkPipelineDynamicStateCreateInfo ds = { VK_STRUCTURE_TYPE_PIPELINE_DYNAMIC_STATE_CREATE_INFO };
    ds.dynamicStateCount = 2; ds.pDynamicStates = dyn;
    VkPipelineRenderingCreateInfo ri = { VK_STRUCTURE_TYPE_PIPELINE_RENDERING_CREATE_INFO };
    ri.colorAttachmentCount = 1; ri.pColorAttachmentFormats = &format;
    VkGraphicsPipelineCreateInfo gi = { VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO };
    gi.pNext = &ri; gi.stageCount = 2; gi.pStages = st; gi.pVertexInputState = &vin; gi.pInputAssemblyState = &ia;
    gi.pViewportState = &vp; gi.pRasterizationState = &rs; gi.pMultisampleState = &ms; gi.pColorBlendState = &cbs;
    gi.pDynamicState = &ds; gi.layout = pl;
    VkPipeline p = VK_NULL_HANDLE;
    VkResult r = vkCreateGraphicsPipelines(dev, VK_NULL_HANDLE, 1, &gi, NULL, &p);
    if (r != VK_SUCCESS) say("INFO vkCreateGraphicsPipelines: %s", vk_result(r));
    return p;
}

/* Clears view to the scene's background and draws into it. instances 0:
 * the full-screen triangle. */
static void draw(VkCommandBuffer cb, VkImageView view, uint32_t w, uint32_t h, VkPipeline p, VkPipelineLayout pl,
                 const struct consts *k, uint32_t instances)
{
    VkRenderingAttachmentInfo ca = { VK_STRUCTURE_TYPE_RENDERING_ATTACHMENT_INFO };
    ca.imageView = view; ca.imageLayout = VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL;
    ca.loadOp = VK_ATTACHMENT_LOAD_OP_CLEAR; ca.storeOp = VK_ATTACHMENT_STORE_OP_STORE;
    ca.clearValue.color.float32[0] = 0.05f; ca.clearValue.color.float32[1] = 0.05f;
    ca.clearValue.color.float32[2] = 0.1f; ca.clearValue.color.float32[3] = 1.0f;
    VkRenderingInfo ri = { VK_STRUCTURE_TYPE_RENDERING_INFO };
    ri.renderArea.extent.width = w; ri.renderArea.extent.height = h; ri.layerCount = 1;
    ri.colorAttachmentCount = 1; ri.pColorAttachments = &ca;
    vkCmdBeginRendering(cb, &ri);
    VkViewport v = { 0, 0, (float)w, (float)h, 0, 1 };
    VkRect2D s = { { 0, 0 }, { w, h } };
    vkCmdSetViewport(cb, 0, 1, &v);
    vkCmdSetScissor(cb, 0, 1, &s);
    vkCmdBindPipeline(cb, VK_PIPELINE_BIND_POINT_GRAPHICS, p);
    if (instances) {
        vkCmdPushConstants(cb, pl, VK_SHADER_STAGE_VERTEX_BIT, 0, sizeof(*k), k);
        vkCmdDraw(cb, 6, instances, 0, 0);
    } else {
        vkCmdDraw(cb, 3, 1, 0, 0);
    }
    vkCmdEndRendering(cb);
}

/* Copies the 256x256 corner of t (in COLOR_ATTACHMENT_OPTIMAL) into rb. */
static void read_corner(VkCommandBuffer cb, struct target *t, VkBuffer rb)
{
    layout(cb, t->image, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
           VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT, VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT,
           VK_PIPELINE_STAGE_TRANSFER_BIT, VK_ACCESS_TRANSFER_READ_BIT);
    VkBufferImageCopy c;
    ZERO(c);
    c.imageSubresource.aspectMask = VK_IMAGE_ASPECT_COLOR_BIT; c.imageSubresource.layerCount = 1;
    c.imageExtent.width = TEX; c.imageExtent.height = TEX; c.imageExtent.depth = 1;
    vkCmdCopyImageToBuffer(cb, t->image, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, rb, 1, &c);
    VkBufferMemoryBarrier hb = { VK_STRUCTURE_TYPE_BUFFER_MEMORY_BARRIER };
    hb.srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT; hb.dstAccessMask = VK_ACCESS_HOST_READ_BIT;
    hb.srcQueueFamilyIndex = hb.dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED;
    hb.buffer = rb; hb.size = VK_WHOLE_SIZE;
    vkCmdPipelineBarrier(cb, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_HOST_BIT, 0, 0, NULL, 1, &hb, 0, NULL);
}

/* ---- the device ----------------------------------------------------- */

static const char *device_type(VkPhysicalDeviceType t)
{
    switch (t) {
    case VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU: return "integrated GPU";
    case VK_PHYSICAL_DEVICE_TYPE_DISCRETE_GPU: return "discrete GPU";
    case VK_PHYSICAL_DEVICE_TYPE_VIRTUAL_GPU: return "virtual GPU";
    case VK_PHYSICAL_DEVICE_TYPE_CPU: return "CPU";
    default: return "other";
    }
}

static void list_devices(VkPhysicalDevice *pick)
{
    VkPhysicalDevice devs[16];
    uint32_t n = 16;
    VkResult r = vkEnumeratePhysicalDevices(inst, &n, devs);
    check((r == VK_SUCCESS || r == VK_INCOMPLETE) && n > 0, "Vulkan lists a device");
    *pick = VK_NULL_HANDLE;
    for (uint32_t i = 0; i < n; i++) {
        VkPhysicalDeviceDriverProperties drv = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES };
        VkPhysicalDeviceProperties2 p = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2 };
        p.pNext = &drv;
        vkGetPhysicalDeviceProperties2(devs[i], &p);
        uint32_t v = p.properties.apiVersion;
        say("INFO device %u: %s (%s, vendor %04x device %04x, Vulkan %u.%u.%u)", i, p.properties.deviceName,
            device_type(p.properties.deviceType), p.properties.vendorID, p.properties.deviceID,
            VK_API_VERSION_MAJOR(v), VK_API_VERSION_MINOR(v), VK_API_VERSION_PATCH(v));
        say("INFO   driver: %s, %s (driver id %d, conformance %u.%u.%u.%u)", drv.driverName, drv.driverInfo,
            (int)drv.driverID, drv.conformanceVersion.major, drv.conformanceVersion.minor,
            drv.conformanceVersion.subminor, drv.conformanceVersion.patch);
        if (!*pick && p.properties.deviceType != VK_PHYSICAL_DEVICE_TYPE_CPU) *pick = devs[i];
    }
}

/* What games and DXVK (in the guest, for D3D9 games) look at. */
static void report_device(VkPhysicalDeviceVulkan12Features *f12, VkPhysicalDeviceVulkan13Features *f13)
{
    static const char *const interesting[] = {
        "VK_KHR_swapchain", "VK_KHR_present_wait", "VK_KHR_present_id", "VK_EXT_swapchain_maintenance1",
        "VK_EXT_robustness2", "VK_EXT_graphics_pipeline_library", "VK_EXT_extended_dynamic_state3",
        "VK_EXT_descriptor_buffer", "VK_EXT_shader_object", "VK_EXT_mesh_shader",
        "VK_KHR_ray_tracing_pipeline", "VK_KHR_ray_query", "VK_KHR_acceleration_structure",
        "VK_KHR_fragment_shading_rate", "VK_EXT_memory_budget", "VK_KHR_video_decode_queue",
        "VK_KHR_external_memory_win32", "VK_KHR_external_semaphore_win32",
    };
    char line[1024], *w = line;
    w += wsprintfA(w, "INFO %u device extensions; of interest, present:", n_exts);
    for (unsigned i = 0; i < ARRAYSIZE(interesting); i++)
        if (has_ext(interesting[i])) w += wsprintfA(w, " %s", interesting[i] + 3);
    say("%s", line);
    w = line;
    w += wsprintfA(w, "INFO   absent:");
    for (unsigned i = 0; i < ARRAYSIZE(interesting); i++)
        if (!has_ext(interesting[i])) w += wsprintfA(w, " %s", interesting[i] + 3);
    say("%s", line);
    say("INFO Vulkan 1.2/1.3 features: timeline semaphores %u, buffer device address %u, descriptor indexing "
        "(runtime arrays %u), dynamic rendering %u, synchronization2 %u, maintenance4 %u",
        f12->timelineSemaphore, f12->bufferDeviceAddress, f12->runtimeDescriptorArray, f13->dynamicRendering,
        f13->synchronization2, f13->maintenance4);

    for (uint32_t i = 0; i < memprops.memoryHeapCount; i++) {
        VkMemoryHeap h = memprops.memoryHeaps[i];
        char types[256], *t = types;
        *t = 0;
        for (uint32_t j = 0; j < memprops.memoryTypeCount; j++) {
            if (memprops.memoryTypes[j].heapIndex != i) continue;
            VkMemoryPropertyFlags fl = memprops.memoryTypes[j].propertyFlags;
            t += wsprintfA(t, " [%s%s%s%s]", (fl & VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT) ? "local " : "",
                           (fl & VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT) ? "visible " : "",
                           (fl & VK_MEMORY_PROPERTY_HOST_COHERENT_BIT) ? "coherent " : "",
                           (fl & VK_MEMORY_PROPERTY_HOST_CACHED_BIT) ? "cached" : "");
        }
        say("INFO memory heap %u: %u MiB%s, types%s", i, (unsigned)(h.size >> 20),
            (h.flags & VK_MEMORY_HEAP_DEVICE_LOCAL_BIT) ? " device-local" : "", types);
    }
}

/* ---- the tests ------------------------------------------------------ */

static void test_compute(VkCommandBuffer cb)
{
    VkDeviceMemory gm, hm;
    VkBuffer gb = make_buffer(CS_N * 4, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_TRANSFER_SRC_BIT,
                              VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT, &gm);
    VkBuffer hb = make_buffer(CS_N * 4, VK_BUFFER_USAGE_TRANSFER_DST_BIT,
                              VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT, &hm);
    if (!gb || !hb) { check(0, "Vulkan compute: buffers"); return; }

    VkDescriptorSetLayoutBinding bind;
    ZERO(bind);
    bind.descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER; bind.descriptorCount = 1;
    bind.stageFlags = VK_SHADER_STAGE_COMPUTE_BIT;
    VkDescriptorSetLayoutCreateInfo li = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO };
    li.bindingCount = 1; li.pBindings = &bind;
    VkDescriptorSetLayout dsl;
    vkCreateDescriptorSetLayout(dev, &li, NULL, &dsl);
    VkPipelineLayoutCreateInfo pli = { VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO };
    pli.setLayoutCount = 1; pli.pSetLayouts = &dsl;
    VkPipelineLayout pl;
    vkCreatePipelineLayout(dev, &pli, NULL, &pl);
    VkShaderModule cs = shader(squares_comp, sizeof(squares_comp));
    VkComputePipelineCreateInfo ci = { VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO };
    ci.stage.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO;
    ci.stage.stage = VK_SHADER_STAGE_COMPUTE_BIT; ci.stage.module = cs; ci.stage.pName = "main";
    ci.layout = pl;
    VkPipeline p = VK_NULL_HANDLE;
    VkResult r = vkCreateComputePipelines(dev, VK_NULL_HANDLE, 1, &ci, NULL, &p);
    check(r == VK_SUCCESS, "Vulkan compute pipeline");
    VkDescriptorPoolSize ps = { VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1 };
    VkDescriptorPoolCreateInfo dpi = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO };
    dpi.maxSets = 1; dpi.poolSizeCount = 1; dpi.pPoolSizes = &ps;
    VkDescriptorPool dp;
    vkCreateDescriptorPool(dev, &dpi, NULL, &dp);
    VkDescriptorSetAllocateInfo dai = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO };
    dai.descriptorPool = dp; dai.descriptorSetCount = 1; dai.pSetLayouts = &dsl;
    VkDescriptorSet set;
    vkAllocateDescriptorSets(dev, &dai, &set);
    VkDescriptorBufferInfo dbi = { gb, 0, VK_WHOLE_SIZE };
    VkWriteDescriptorSet wd = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET };
    wd.dstSet = set; wd.descriptorCount = 1; wd.descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER;
    wd.pBufferInfo = &dbi;
    vkUpdateDescriptorSets(dev, 1, &wd, 0, NULL);

    if (r == VK_SUCCESS) {
        begin(cb);
        vkCmdBindPipeline(cb, VK_PIPELINE_BIND_POINT_COMPUTE, p);
        vkCmdBindDescriptorSets(cb, VK_PIPELINE_BIND_POINT_COMPUTE, pl, 0, 1, &set, 0, NULL);
        vkCmdDispatch(cb, CS_N / 64, 1, 1);
        VkMemoryBarrier mb = { VK_STRUCTURE_TYPE_MEMORY_BARRIER };
        mb.srcAccessMask = VK_ACCESS_SHADER_WRITE_BIT; mb.dstAccessMask = VK_ACCESS_TRANSFER_READ_BIT;
        vkCmdPipelineBarrier(cb, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 1, &mb,
                             0, NULL, 0, NULL);
        VkBufferCopy copy = { 0, 0, CS_N * 4 };
        vkCmdCopyBuffer(cb, gb, hb, 1, &copy);
        mb.srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT; mb.dstAccessMask = VK_ACCESS_HOST_READ_BIT;
        vkCmdPipelineBarrier(cb, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_HOST_BIT, 0, 1, &mb, 0, NULL, 0,
                             NULL);
        r = submit_wait(cb);
        void *data = NULL;
        if (r == VK_SUCCESS && vkMapMemory(dev, hm, 0, VK_WHOLE_SIZE, 0, &data) == VK_SUCCESS) {
            int bad = check_squares(data);
            vkUnmapMemory(dev, hm);
            check(bad == 0, "Vulkan compute: all 1048576 results right");
        } else {
            say("INFO compute submit: %s", vk_result(r));
            check(0, "Vulkan compute: reading the buffer back");
        }
    }
    vkDestroyPipeline(dev, p, NULL);
    vkDestroyShaderModule(dev, cs, NULL);
    vkDestroyDescriptorPool(dev, dp, NULL);
    vkDestroyPipelineLayout(dev, pl, NULL);
    vkDestroyDescriptorSetLayout(dev, dsl, NULL);
    vkDestroyBuffer(dev, gb, NULL);
    vkFreeMemory(dev, gm, NULL);
    vkDestroyBuffer(dev, hb, NULL);
    vkFreeMemory(dev, hm, NULL);
}

/* A BC3 texture with its whole mip chain (512x512 down to 1x1), uploaded
 * one level per region as engines do (Godot among them). Each level's
 * blocks decode to one colour and alpha of its own; the test reads every
 * level back byte for byte, and samples each with textureLod. Levels under
 * 4x4 still take a whole block. */
static int bc_textures;

enum { BC_SIZE = 512, BC_LEVELS = 10 };

static void bc_level_expected(uint32_t l, unsigned *r5, unsigned *g6, unsigned *b5, unsigned *a8)
{
    *r5 = l * 3; *g6 = 63 - l * 6; *b5 = 31 - l * 3; *a8 = 255 - l * 20;
}

static void test_bc_mips(VkCommandBuffer cb)
{
    if (!bc_textures) { say("INFO no BC textures on this device"); return; }
    VkDeviceSize off[BC_LEVELS + 1];
    uint32_t bw[BC_LEVELS], bh[BC_LEVELS];
    off[0] = 0;
    for (uint32_t l = 0; l < BC_LEVELS; l++) {
        uint32_t w = BC_SIZE >> l; if (!w) w = 1;
        bw[l] = bh[l] = (w + 3) / 4;
        off[l + 1] = off[l] + (VkDeviceSize)bw[l] * bh[l] * 16;
    }
    VkDeviceMemory um, rm, sm;
    VkBuffer up = make_buffer(off[BC_LEVELS], VK_BUFFER_USAGE_TRANSFER_SRC_BIT,
                              VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT, &um);
    VkBuffer rb = make_buffer(off[BC_LEVELS], VK_BUFFER_USAGE_TRANSFER_DST_BIT,
                              VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT, &rm);
    VkBuffer sb = make_buffer(16 * 16, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,
                              VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT, &sm);
    if (!up || !rb || !sb) { check(0, "Vulkan BC3 mips: buffers"); return; }
    unsigned char *u = NULL;
    vkMapMemory(dev, um, 0, VK_WHOLE_SIZE, 0, (void **)&u);
    for (uint32_t l = 0; l < BC_LEVELS; l++) {
        unsigned r5, g6, b5, a8;
        bc_level_expected(l, &r5, &g6, &b5, &a8);
        unsigned c = (r5 << 11) | (g6 << 5) | b5;
        for (VkDeviceSize o = off[l]; o < off[l + 1]; o += 16) {
            unsigned char *k = u + o;
            memset(k, 0, 16);
            k[0] = (unsigned char)a8;              /* alpha0; all alpha indices 0 */
            k[8] = c & 0xff; k[9] = c >> 8;        /* colour0; all colour indices 0 */
        }
    }
    vkUnmapMemory(dev, um);

    VkImageCreateInfo ii = { VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO };
    ii.imageType = VK_IMAGE_TYPE_2D; ii.format = VK_FORMAT_BC3_UNORM_BLOCK;
    ii.extent.width = ii.extent.height = BC_SIZE; ii.extent.depth = 1;
    ii.mipLevels = BC_LEVELS; ii.arrayLayers = 1; ii.samples = VK_SAMPLE_COUNT_1_BIT;
    ii.tiling = VK_IMAGE_TILING_OPTIMAL;
    ii.usage = VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT;
    VkImage img = VK_NULL_HANDLE;
    VkDeviceMemory im = VK_NULL_HANDLE;
    VkResult r = vkCreateImage(dev, &ii, NULL, &img);
    if (r == VK_SUCCESS) {
        VkMemoryRequirements req;
        vkGetImageMemoryRequirements(dev, img, &req);
        VkMemoryAllocateInfo ai = { VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO };
        ai.allocationSize = req.size;
        ai.memoryTypeIndex = memory_type(req.memoryTypeBits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT);
        r = vkAllocateMemory(dev, &ai, NULL, &im);
        if (r == VK_SUCCESS) vkBindImageMemory(dev, img, im, 0);
    }
    check(r == VK_SUCCESS, "Vulkan BC3 texture, 512x512 with 10 levels");
    if (r != VK_SUCCESS) return;

    VkBufferImageCopy reg[BC_LEVELS];
    for (uint32_t l = 0; l < BC_LEVELS; l++) {
        ZERO(reg[l]);
        uint32_t w = BC_SIZE >> l; if (!w) w = 1;
        reg[l].bufferOffset = off[l];
        reg[l].imageSubresource.aspectMask = VK_IMAGE_ASPECT_COLOR_BIT;
        reg[l].imageSubresource.mipLevel = l; reg[l].imageSubresource.layerCount = 1;
        reg[l].imageExtent.width = w; reg[l].imageExtent.height = w; reg[l].imageExtent.depth = 1;
    }
    VkImageMemoryBarrier b = { VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER };
    b.srcQueueFamilyIndex = b.dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED;
    b.image = img; b.subresourceRange.aspectMask = VK_IMAGE_ASPECT_COLOR_BIT;
    b.subresourceRange.levelCount = VK_REMAINING_MIP_LEVELS; b.subresourceRange.layerCount = 1;
    begin(cb);
    b.oldLayout = VK_IMAGE_LAYOUT_UNDEFINED; b.newLayout = VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL;
    b.dstAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT;
    vkCmdPipelineBarrier(cb, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 0, NULL, 0, NULL, 1, &b);
    /* one call per level, as Godot's texture upload does */
    for (uint32_t l = 0; l < BC_LEVELS; l++)
        vkCmdCopyBufferToImage(cb, up, img, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1, &reg[l]);
    b.oldLayout = VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL; b.newLayout = VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL;
    b.srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT; b.dstAccessMask = VK_ACCESS_TRANSFER_READ_BIT;
    vkCmdPipelineBarrier(cb, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 0, NULL, 0, NULL, 1, &b);
    vkCmdCopyImageToBuffer(cb, img, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, rb, BC_LEVELS, reg);
    b.oldLayout = VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL; b.newLayout = VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL;
    b.srcAccessMask = VK_ACCESS_TRANSFER_READ_BIT; b.dstAccessMask = VK_ACCESS_SHADER_READ_BIT;
    vkCmdPipelineBarrier(cb, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT, 0, 0, NULL, 0, NULL, 1, &b);
    VkMemoryBarrier mb = { VK_STRUCTURE_TYPE_MEMORY_BARRIER };
    mb.srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT; mb.dstAccessMask = VK_ACCESS_HOST_READ_BIT;
    vkCmdPipelineBarrier(cb, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_HOST_BIT, 0, 1, &mb, 0, NULL, 0, NULL);
    r = submit_wait(cb);
    check(r == VK_SUCCESS, "Vulkan BC3 mips uploaded and read back");
    if (r == VK_SUCCESS) {
        unsigned char *got = NULL, *want = NULL;
        vkMapMemory(dev, rm, 0, VK_WHOLE_SIZE, 0, (void **)&got);
        vkMapMemory(dev, um, 0, VK_WHOLE_SIZE, 0, (void **)&want);
        int bad_levels = 0;
        for (uint32_t l = 0; l < BC_LEVELS; l++) {
            int bad = 0;
            for (VkDeviceSize o = off[l]; o < off[l + 1]; o += 16) {
                int diff = 0;
                for (int k = 0; k < 16; k++) diff |= got[o + k] != want[o + k];
                bad += diff;
            }
            if (bad) {
                bad_levels++;
                say("INFO BC3 level %u (%ux%u blocks): %d blocks wrong, first %02x%02x..%02x%02x", l, bw[l], bh[l], bad,
                    got[off[l]], got[off[l] + 1], got[off[l] + 8], got[off[l] + 9]);
            }
        }
        vkUnmapMemory(dev, rm);
        vkUnmapMemory(dev, um);
        check(bad_levels == 0, "Vulkan BC3 mips: every level's blocks read back as uploaded");
    }

    /* sampling each level */
    VkImageViewCreateInfo vi = { VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO };
    vi.image = img; vi.viewType = VK_IMAGE_VIEW_TYPE_2D; vi.format = VK_FORMAT_BC3_UNORM_BLOCK;
    vi.subresourceRange.aspectMask = VK_IMAGE_ASPECT_COLOR_BIT;
    vi.subresourceRange.levelCount = BC_LEVELS; vi.subresourceRange.layerCount = 1;
    VkImageView view = VK_NULL_HANDLE;
    vkCreateImageView(dev, &vi, NULL, &view);
    VkSamplerCreateInfo si = { VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO };
    si.magFilter = si.minFilter = VK_FILTER_LINEAR; si.mipmapMode = VK_SAMPLER_MIPMAP_MODE_LINEAR;
    si.addressModeU = si.addressModeV = si.addressModeW = VK_SAMPLER_ADDRESS_MODE_REPEAT;
    si.maxLod = VK_LOD_CLAMP_NONE;
    VkSampler smp = VK_NULL_HANDLE;
    vkCreateSampler(dev, &si, NULL, &smp);
    VkDescriptorSetLayoutBinding bind[2];
    ZERO(bind);
    bind[0].binding = 0; bind[0].descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER;
    bind[0].descriptorCount = 1; bind[0].stageFlags = VK_SHADER_STAGE_COMPUTE_BIT;
    bind[1].binding = 1; bind[1].descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER;
    bind[1].descriptorCount = 1; bind[1].stageFlags = VK_SHADER_STAGE_COMPUTE_BIT;
    VkDescriptorSetLayoutCreateInfo li = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO };
    li.bindingCount = 2; li.pBindings = bind;
    VkDescriptorSetLayout dsl;
    vkCreateDescriptorSetLayout(dev, &li, NULL, &dsl);
    VkPipelineLayoutCreateInfo pli = { VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO };
    pli.setLayoutCount = 1; pli.pSetLayouts = &dsl;
    VkPipelineLayout pl;
    vkCreatePipelineLayout(dev, &pli, NULL, &pl);
    VkShaderModule cs = shader(mips_comp, sizeof(mips_comp));
    VkComputePipelineCreateInfo ci = { VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO };
    ci.stage.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO;
    ci.stage.stage = VK_SHADER_STAGE_COMPUTE_BIT; ci.stage.module = cs; ci.stage.pName = "main";
    ci.layout = pl;
    VkPipeline p = VK_NULL_HANDLE;
    r = vkCreateComputePipelines(dev, VK_NULL_HANDLE, 1, &ci, NULL, &p);
    VkDescriptorPoolSize ps[2] = { { VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1 }, { VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1 } };
    VkDescriptorPoolCreateInfo dpi = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO };
    dpi.maxSets = 1; dpi.poolSizeCount = 2; dpi.pPoolSizes = ps;
    VkDescriptorPool dp;
    vkCreateDescriptorPool(dev, &dpi, NULL, &dp);
    VkDescriptorSetAllocateInfo dai = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO };
    dai.descriptorPool = dp; dai.descriptorSetCount = 1; dai.pSetLayouts = &dsl;
    VkDescriptorSet set;
    vkAllocateDescriptorSets(dev, &dai, &set);
    VkDescriptorImageInfo dii = { smp, view, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL };
    VkDescriptorBufferInfo dbi = { sb, 0, VK_WHOLE_SIZE };
    VkWriteDescriptorSet wd[2] = { { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET }, { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET } };
    wd[0].dstSet = set; wd[0].dstBinding = 0; wd[0].descriptorCount = 1;
    wd[0].descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER; wd[0].pImageInfo = &dii;
    wd[1].dstSet = set; wd[1].dstBinding = 1; wd[1].descriptorCount = 1;
    wd[1].descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER; wd[1].pBufferInfo = &dbi;
    vkUpdateDescriptorSets(dev, 2, wd, 0, NULL);
    if (r == VK_SUCCESS && view && smp) {
        begin(cb);
        vkCmdBindPipeline(cb, VK_PIPELINE_BIND_POINT_COMPUTE, p);
        vkCmdBindDescriptorSets(cb, VK_PIPELINE_BIND_POINT_COMPUTE, pl, 0, 1, &set, 0, NULL);
        vkCmdDispatch(cb, 1, 1, 1);
        mb.srcAccessMask = VK_ACCESS_SHADER_WRITE_BIT; mb.dstAccessMask = VK_ACCESS_HOST_READ_BIT;
        vkCmdPipelineBarrier(cb, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT, VK_PIPELINE_STAGE_HOST_BIT, 0, 1, &mb, 0, NULL, 0, NULL);
        r = submit_wait(cb);
        float *v = NULL;
        if (r == VK_SUCCESS && vkMapMemory(dev, sm, 0, VK_WHOLE_SIZE, 0, (void **)&v) == VK_SUCCESS) {
            int bad = 0;
            for (uint32_t i = 0; i < 16; i++) {
                uint32_t l = i < BC_LEVELS ? i : BC_LEVELS - 1;
                unsigned r5, g6, b5, a8;
                bc_level_expected(l, &r5, &g6, &b5, &a8);
                float e[4] = { r5 / 31.0f, g6 / 63.0f, b5 / 31.0f, a8 / 255.0f };
                int off_by = 0;
                for (int c = 0; c < 4; c++) off_by |= v[i * 4 + c] < e[c] - 0.02f || v[i * 4 + c] > e[c] + 0.02f;
                if (off_by) {
                    bad++;
                    say("INFO BC3 textureLod(%u): got %.3f %.3f %.3f %.3f, want %.3f %.3f %.3f %.3f", i,
                        v[i * 4], v[i * 4 + 1], v[i * 4 + 2], v[i * 4 + 3], e[0], e[1], e[2], e[3]);
                }
            }
            vkUnmapMemory(dev, sm);
            check(bad == 0, "Vulkan BC3 mips: textureLod gives every level's colour and alpha");
        } else check(0, "Vulkan BC3 mips: sampling");
    } else check(0, "Vulkan BC3 mips: sampling pipeline");
    vkDestroyPipeline(dev, p, NULL);
    vkDestroyShaderModule(dev, cs, NULL);
    vkDestroyDescriptorPool(dev, dp, NULL);
    vkDestroyPipelineLayout(dev, pl, NULL);
    vkDestroyDescriptorSetLayout(dev, dsl, NULL);
    vkDestroySampler(dev, smp, NULL);
    vkDestroyImageView(dev, view, NULL);
    vkDestroyImage(dev, img, NULL);
    vkFreeMemory(dev, im, NULL);
    vkDestroyBuffer(dev, up, NULL); vkFreeMemory(dev, um, NULL);
    vkDestroyBuffer(dev, rb, NULL); vkFreeMemory(dev, rm, NULL);
    vkDestroyBuffer(dev, sb, NULL); vkFreeMemory(dev, sm, NULL);
}

/* Fences first: an empty submission, then one with a fence only. */
static void test_fences(VkCommandBuffer cb)
{
    char a[32];
    begin(cb);
    double t0 = now_ms();
    VkResult r = submit_wait(cb);
    check(r == VK_SUCCESS, "Vulkan an empty command buffer completes (its fence signalled)");
    if (r == VK_SUCCESS) say("INFO an empty submission took %s ms", fmt2(now_ms() - t0, a));
    vkResetFences(dev, 1, &one_shot_fence);
    t0 = now_ms();
    r = vkQueueSubmit(queue, 0, NULL, one_shot_fence);
    if (r == VK_SUCCESS) r = wait_fence(one_shot_fence, "a submission of no command buffers");
    if (r != VK_SUCCESS) {
        VkFenceCreateInfo fi = { VK_STRUCTURE_TYPE_FENCE_CREATE_INFO };
        vkCreateFence(dev, &fi, NULL, &one_shot_fence);
    }
    check(r == VK_SUCCESS, "Vulkan a fence-only submission completes");
    if (r == VK_SUCCESS) say("INFO a fence-only submission took %s ms", fmt2(now_ms() - t0, a));
}

/* A 4 KiB buffer in one memory type, mapped. */
struct mapped { VkBuffer b; VkDeviceMemory m; volatile uint32_t *p; };

static int map_type(struct mapped *x, uint32_t type)
{
    VkBufferCreateInfo bi = { VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO };
    bi.size = 4096; bi.usage = VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT;
    ZERO(*x);
    if (vkCreateBuffer(dev, &bi, NULL, &x->b) != VK_SUCCESS) return 0;
    VkMemoryRequirements req;
    vkGetBufferMemoryRequirements(dev, x->b, &req);
    if (!(req.memoryTypeBits & (1u << type))) return -1;
    VkMemoryAllocateInfo ai = { VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO };
    ai.allocationSize = req.size; ai.memoryTypeIndex = type;
    if (vkAllocateMemory(dev, &ai, NULL, &x->m) != VK_SUCCESS) return 0;
    vkBindBufferMemory(dev, x->b, x->m, 0);
    void *ptr = NULL;
    if (vkMapMemory(dev, x->m, 0, VK_WHOLE_SIZE, 0, &ptr) != VK_SUCCESS) return 0;
    x->p = ptr;
    return 1;
}

static void unmap_type(struct mapped *x)
{
    if (x->p) vkUnmapMemory(dev, x->m);
    vkDestroyBuffer(dev, x->b, NULL);
    vkFreeMemory(dev, x->m, NULL);
}

static uint32_t count_not(volatile uint32_t *p, uint32_t v)
{
    uint32_t bad = 0;
    for (int i = 0; i < 1024; i++) bad += p[i] != v;
    return bad;
}

/* For each host-visible, coherent memory type: does the CPU see what the
 * GPU wrote (after having read the old contents, so they may be cached),
 * and does the GPU see what the CPU wrote? Coherent memory must do both
 * with no flush. "ref" is a cached type, the reference for copies. */
static void test_coherency(VkCommandBuffer cb)
{
    uint32_t ref = ~0u;
    for (uint32_t t = 0; t < memprops.memoryTypeCount; t++) {
        VkMemoryPropertyFlags f = memprops.memoryTypes[t].propertyFlags;
        if ((f & VK_MEMORY_PROPERTY_HOST_CACHED_BIT) && (f & VK_MEMORY_PROPERTY_HOST_COHERENT_BIT) &&
            !(f & VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT)) { ref = t; break; }
    }
    int all_ok = 1;
    for (uint32_t t = 0; t < memprops.memoryTypeCount; t++) {
        VkMemoryPropertyFlags f = memprops.memoryTypes[t].propertyFlags;
        if (!(f & VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT) || !(f & VK_MEMORY_PROPERTY_HOST_COHERENT_BIT)) continue;
        struct mapped x, r;
        int got = map_type(&x, t);
        if (got < 0) {
            unmap_type(&x);
            continue; /* not for buffers, as the 32-bit address types */
        }
        if (!got || (ref != ~0u && map_type(&r, ref) != 1)) {
            say("INFO memory type %u: can't allocate and map a buffer", t);
            all_ok = 0;
            unmap_type(&x);
            continue;
        }
        /* GPU -> CPU */
        for (int i = 0; i < 1024; i++) x.p[i] = 0x11111111u;
        uint32_t seen = count_not(x.p, 0x11111111u);
        begin(cb);
        vkCmdFillBuffer(cb, x.b, 0, 4096, 0x22222222u);
        VkMemoryBarrier mb = { VK_STRUCTURE_TYPE_MEMORY_BARRIER };
        mb.srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT; mb.dstAccessMask = VK_ACCESS_HOST_READ_BIT;
        vkCmdPipelineBarrier(cb, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_HOST_BIT, 0, 1, &mb, 0, NULL, 0, NULL);
        VkResult res = submit_wait(cb);
        uint32_t stale = res == VK_SUCCESS ? count_not(x.p, 0x22222222u) : 1024;
        /* CPU -> GPU, read back through the reference type */
        uint32_t lost = 1024;
        if (res == VK_SUCCESS && ref != ~0u) {
            for (int i = 0; i < 1024; i++) x.p[i] = 0x33333333u;
            for (int i = 0; i < 1024; i++) r.p[i] = 0;
            begin(cb);
            mb.srcAccessMask = VK_ACCESS_HOST_WRITE_BIT; mb.dstAccessMask = VK_ACCESS_TRANSFER_READ_BIT;
            vkCmdPipelineBarrier(cb, VK_PIPELINE_STAGE_HOST_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 1, &mb, 0, NULL, 0, NULL);
            VkBufferCopy c = { 0, 0, 4096 };
            vkCmdCopyBuffer(cb, x.b, r.b, 1, &c);
            mb.srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT; mb.dstAccessMask = VK_ACCESS_HOST_READ_BIT;
            vkCmdPipelineBarrier(cb, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_HOST_BIT, 0, 1, &mb, 0, NULL, 0, NULL);
            if (submit_wait(cb) == VK_SUCCESS) lost = count_not(r.p, 0x33333333u);
        }
        say("INFO memory type %u (heap %u%s%s): CPU writes %u/1024 wrong on read, GPU writes %u/1024 unseen by the CPU, "
            "CPU writes %u/1024 unseen by the GPU", t, memprops.memoryTypes[t].heapIndex,
            (f & VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT) ? ", device-local" : "",
            (f & VK_MEMORY_PROPERTY_HOST_CACHED_BIT) ? ", cached" : ", uncached", seen, stale, lost);
        if (seen || stale || lost) all_ok = 0;
        unmap_type(&x);
        if (ref != ~0u) unmap_type(&r);
    }
    check(all_ok, "Vulkan coherent memory is coherent both ways, in every host-visible type");
}

static VkPipelineLayout scene_layout;
static VkShaderModule vs_full, fs_full, vs_scene, fs_scene;

/* Draws into a 256x256 target with p, reads it back into rb. */
static void *draw_and_read(VkCommandBuffer cb, struct target *t, VkBuffer rb, VkDeviceMemory rm, VkPipeline p,
                           uint32_t instances)
{
    struct consts k = { 0.25f, 1.0f };
    begin(cb);
    layout(cb, t->image, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
           VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT, 0, VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,
           VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT);
    draw(cb, t->view, t->w, t->h, p, scene_layout, &k, instances);
    read_corner(cb, t, rb);
    VkResult r = submit_wait(cb);
    void *data = NULL;
    if (r != VK_SUCCESS) {
        say("INFO submit: %s", vk_result(r));
        return NULL;
    }
    if (vkMapMemory(dev, rm, 0, VK_WHOLE_SIZE, 0, &data) != VK_SUCCESS) return NULL;
    return data;
}

static void test_drawing(VkCommandBuffer cb)
{
    struct target t;
    VkDeviceMemory rm;
    VkBuffer rb = make_buffer(TEX * TEX * 4, VK_BUFFER_USAGE_TRANSFER_DST_BIT,
                              VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT, &rm);
    if (!rb || !make_target(&t, TEX, TEX, VK_FORMAT_R8G8B8A8_UNORM)) { check(0, "Vulkan drawing: images"); return; }
    VkPipeline full = graphics_pipeline(scene_layout, vs_full, fs_full, VK_FORMAT_R8G8B8A8_UNORM);
    VkPipeline scene = graphics_pipeline(scene_layout, vs_scene, fs_scene, VK_FORMAT_R8G8B8A8_UNORM);
    check(full && scene, "Vulkan graphics pipelines");
    if (full) {
        void *data = draw_and_read(cb, &t, rb, rm, full, 0);
        if (data) {
            int bad = check_gradient(data, TEX * 4);
            vkUnmapMemory(dev, rm);
            check(bad == 0, "Vulkan drawing: every pixel of the gradient right");
        } else check(0, "Vulkan drawing: reading the image back");
    }
    if (scene) {
        void *data = draw_and_read(cb, &t, rb, rm, scene, 4096);
        int coloured = 0;
        if (data) {
            coloured = scene_drawn(data, TEX * 4, 0);
            vkUnmapMemory(dev, rm);
        }
        check(coloured > 1000, "Vulkan instanced scene drawn (4096 quads)");
    }
    vkDestroyPipeline(dev, full, NULL);
    vkDestroyPipeline(dev, scene, NULL);
    free_target(&t);
    vkDestroyBuffer(dev, rb, NULL);
    vkFreeMemory(dev, rm, NULL);
}

#define PRESENT_SECS 4.0
#define OFFSCREEN_FRAMES 3000
#define IN_FLIGHT 2

static const char *present_mode(VkPresentModeKHR m)
{
    switch (m) {
    case VK_PRESENT_MODE_IMMEDIATE_KHR: return "immediate";
    case VK_PRESENT_MODE_MAILBOX_KHR: return "mailbox";
    case VK_PRESENT_MODE_FIFO_KHR: return "fifo";
    case VK_PRESENT_MODE_FIFO_RELAXED_KHR: return "fifo-relaxed";
    default: return "other";
    }
}

static void test_present(void)
{
    HWND wnd = make_window("lyon-vktest: Vulkan");
    pump();
    VkWin32SurfaceCreateInfoKHR si = { VK_STRUCTURE_TYPE_WIN32_SURFACE_CREATE_INFO_KHR };
    si.hinstance = GetModuleHandleA(NULL); si.hwnd = wnd;
    VkSurfaceKHR surf = VK_NULL_HANDLE;
    VkResult r = vkCreateWin32SurfaceKHR(inst, &si, NULL, &surf);
    VkBool32 ok = VK_FALSE;
    if (r == VK_SUCCESS) vkGetPhysicalDeviceSurfaceSupportKHR(gpu, qfamily, surf, &ok);
    check(r == VK_SUCCESS && ok, "Vulkan window surface, presentable from the queue");
    if (r != VK_SUCCESS || !ok) { DestroyWindow(wnd); return; }

    VkSurfaceCapabilitiesKHR caps;
    vkGetPhysicalDeviceSurfaceCapabilitiesKHR(gpu, surf, &caps);
    VkSurfaceFormatKHR fmts[64];
    uint32_t nf = 64;
    vkGetPhysicalDeviceSurfaceFormatsKHR(gpu, surf, &nf, fmts);
    VkFormat format = fmts[0].format;
    VkColorSpaceKHR space = fmts[0].colorSpace;
    for (uint32_t i = 0; i < nf; i++)
        if (fmts[i].format == VK_FORMAT_B8G8R8A8_UNORM || fmts[i].format == VK_FORMAT_R8G8B8A8_UNORM) {
            format = fmts[i].format; space = fmts[i].colorSpace;
            break;
        }
    VkPresentModeKHR modes[16];
    uint32_t nm = 16;
    vkGetPhysicalDeviceSurfacePresentModesKHR(gpu, surf, &nm, modes);
    char line[256], *w = line;
    w += wsprintfA(w, "INFO surface: %u formats (using %d), images %u..%u, present modes:", nf, (int)format,
                   caps.minImageCount, caps.maxImageCount);
    for (uint32_t i = 0; i < nm; i++) w += wsprintfA(w, " %s", present_mode(modes[i]));
    say("%s", line);

    VkExtent2D ext = caps.currentExtent;
    if (ext.width == 0xffffffffu) { ext.width = 1280; ext.height = 720; }
    uint32_t want = caps.minImageCount + 1;
    if (caps.maxImageCount && want > caps.maxImageCount) want = caps.maxImageCount;
    VkSwapchainCreateInfoKHR sc = { VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR };
    sc.surface = surf; sc.minImageCount = want; sc.imageFormat = format; sc.imageColorSpace = space;
    sc.imageExtent = ext; sc.imageArrayLayers = 1; sc.imageUsage = VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT;
    sc.imageSharingMode = VK_SHARING_MODE_EXCLUSIVE; sc.preTransform = caps.currentTransform;
    sc.compositeAlpha = VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR; sc.presentMode = VK_PRESENT_MODE_FIFO_KHR;
    sc.clipped = VK_TRUE;
    VkSwapchainKHR chain = VK_NULL_HANDLE;
    r = vkCreateSwapchainKHR(dev, &sc, NULL, &chain);
    check(r == VK_SUCCESS, "Vulkan swapchain (FIFO)");
    if (r != VK_SUCCESS) {
        say("INFO vkCreateSwapchainKHR: %s", vk_result(r));
        vkDestroySurfaceKHR(inst, surf, NULL);
        DestroyWindow(wnd);
        return;
    }
    VkImage images[16];
    VkImageView views[16];
    VkSemaphore done[16];
    uint32_t ni = 16;
    vkGetSwapchainImagesKHR(dev, chain, &ni, images);
    for (uint32_t i = 0; i < ni; i++) {
        VkImageViewCreateInfo vi = { VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO };
        vi.image = images[i]; vi.viewType = VK_IMAGE_VIEW_TYPE_2D; vi.format = format;
        vi.subresourceRange.aspectMask = VK_IMAGE_ASPECT_COLOR_BIT;
        vi.subresourceRange.levelCount = 1; vi.subresourceRange.layerCount = 1;
        vkCreateImageView(dev, &vi, NULL, &views[i]);
        VkSemaphoreCreateInfo sci = { VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO };
        vkCreateSemaphore(dev, &sci, NULL, &done[i]);
    }
    say("INFO swapchain: %u images of %ux%u", ni, ext.width, ext.height);
    VkPipeline p = graphics_pipeline(scene_layout, vs_scene, fs_scene, format);

    VkCommandBuffer cbs[IN_FLIGHT];
    VkFence fences[IN_FLIGHT];
    VkSemaphore acquired[IN_FLIGHT];
    for (int i = 0; i < IN_FLIGHT; i++) {
        cbs[i] = command_buffer();
        VkFenceCreateInfo fi = { VK_STRUCTURE_TYPE_FENCE_CREATE_INFO };
        fi.flags = VK_FENCE_CREATE_SIGNALED_BIT;
        vkCreateFence(dev, &fi, NULL, &fences[i]);
        VkSemaphoreCreateInfo sci = { VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO };
        vkCreateSemaphore(dev, &sci, NULL, &acquired[i]);
    }

    struct consts k = { 0, (float)ext.width / (float)ext.height };
    int frames = 0, failed = 0;
    double t0 = now_ms();
    while (p && frames < MAX_FRAMES && now_ms() - t0 < PRESENT_SECS * 1000.0) {
        pump();
        int f = frames % IN_FLIGHT;
        if (wait_fence(fences[f], "a frame") != VK_SUCCESS) { failed++; break; }
        uint32_t idx;
        r = vkAcquireNextImageKHR(dev, chain, WAIT_NS, acquired[f], VK_NULL_HANDLE, &idx);
        if (r != VK_SUCCESS && r != VK_SUBOPTIMAL_KHR) {
            if (!failed++) say("INFO vkAcquireNextImageKHR: %s", vk_result(r));
            break;
        }
        frame_at[frames] = now_ms();
        vkResetFences(dev, 1, &fences[f]);
        k.t = (float)((frame_at[frames] - t0) / 1000.0);
        VkCommandBuffer cb = cbs[f];
        begin(cb);
        layout(cb, images[idx], VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
               VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT, 0, VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,
               VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT);
        draw(cb, views[idx], ext.width, ext.height, p, scene_layout, &k, 4096);
        layout(cb, images[idx], VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR,
               VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT, VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT,
               VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT, 0);
        vkEndCommandBuffer(cb);
        VkPipelineStageFlags stage = VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT;
        VkSubmitInfo s = { VK_STRUCTURE_TYPE_SUBMIT_INFO };
        s.waitSemaphoreCount = 1; s.pWaitSemaphores = &acquired[f]; s.pWaitDstStageMask = &stage;
        s.commandBufferCount = 1; s.pCommandBuffers = &cb;
        s.signalSemaphoreCount = 1; s.pSignalSemaphores = &done[idx];
        r = vkQueueSubmit(queue, 1, &s, fences[f]);
        if (r != VK_SUCCESS) {
            if (!failed++) say("INFO vkQueueSubmit: %s", vk_result(r));
            break;
        }
        VkPresentInfoKHR pi = { VK_STRUCTURE_TYPE_PRESENT_INFO_KHR };
        pi.waitSemaphoreCount = 1; pi.pWaitSemaphores = &done[idx];
        pi.swapchainCount = 1; pi.pSwapchains = &chain; pi.pImageIndices = &idx;
        r = vkQueuePresentKHR(queue, &pi);
        if (r != VK_SUCCESS && r != VK_SUBOPTIMAL_KHR && !failed++) say("INFO vkQueuePresentKHR: %s", vk_result(r));
        frames++;
    }
    double secs = (now_ms() - t0) / 1000.0;
    for (int i = 0; i < IN_FLIGHT && !failed; i++) wait_fence(fences[i], "the last frames");
    check(p && frames > 0 && !failed, "Vulkan every acquire, submit and present succeeded");
    if (frames > 1) report_frames("Vulkan", frames, secs);

    for (int i = 0; i < IN_FLIGHT; i++) {
        vkDestroyFence(dev, fences[i], NULL);
        vkDestroySemaphore(dev, acquired[i], NULL);
    }
    for (uint32_t i = 0; i < ni; i++) {
        vkDestroyImageView(dev, views[i], NULL);
        vkDestroySemaphore(dev, done[i], NULL);
    }
    vkDestroyPipeline(dev, p, NULL);
    vkDestroySwapchainKHR(dev, chain, NULL);
    vkDestroySurfaceKHR(inst, surf, NULL);
    DestroyWindow(wnd);
    pump();
}

static void test_offscreen(void)
{
    char a[32];
    struct target t;
    VkDeviceMemory rm;
    VkBuffer rb = make_buffer(TEX * TEX * 4, VK_BUFFER_USAGE_TRANSFER_DST_BIT,
                              VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT, &rm);
    if (!rb || !make_target(&t, 1280, 720, VK_FORMAT_R8G8B8A8_UNORM)) { check(0, "Vulkan offscreen: images"); return; }
    VkPipeline p = graphics_pipeline(scene_layout, vs_scene, fs_scene, VK_FORMAT_R8G8B8A8_UNORM);
    VkCommandBuffer cbs[IN_FLIGHT];
    VkFence fences[IN_FLIGHT];
    for (int i = 0; i < IN_FLIGHT; i++) {
        cbs[i] = command_buffer();
        VkFenceCreateInfo fi = { VK_STRUCTURE_TYPE_FENCE_CREATE_INFO };
        fi.flags = VK_FENCE_CREATE_SIGNALED_BIT;
        vkCreateFence(dev, &fi, NULL, &fences[i]);
    }
    /* into the attachment layout once; each frame clears it */
    VkCommandBuffer cb = cbs[0];
    begin(cb);
    layout(cb, t.image, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
           VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT, 0, VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,
           VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT);
    submit_wait(cb);

    struct consts k = { 0, 1280.0f / 720.0f };
    int failed = 0;
    double t0 = now_ms();
    for (int i = 0; p && i < OFFSCREEN_FRAMES; i++) {
        int f = i % IN_FLIGHT;
        if (wait_fence(fences[f], "an offscreen frame") != VK_SUCCESS) { failed = 1; break; }
        vkResetFences(dev, 1, &fences[f]);
        k.t = i / 120.0f;
        cb = cbs[f];
        begin(cb);
        draw(cb, t.view, t.w, t.h, p, scene_layout, &k, 4096);
        vkEndCommandBuffer(cb);
        VkSubmitInfo s = { VK_STRUCTURE_TYPE_SUBMIT_INFO };
        s.commandBufferCount = 1; s.pCommandBuffers = &cb;
        if (vkQueueSubmit(queue, 1, &s, fences[f]) != VK_SUCCESS) { failed = 1; break; }
    }
    for (int i = 0; i < IN_FLIGHT && !failed; i++)
        if (wait_fence(fences[i], "the last offscreen frames") != VK_SUCCESS) failed = 1;
    double t1 = now_ms();
    cb = cbs[0];
    begin(cb);
    read_corner(cb, &t, rb);
    int coloured = 0;
    void *data = NULL;
    if (p && submit_wait(cb) == VK_SUCCESS && vkMapMemory(dev, rm, 0, VK_WHOLE_SIZE, 0, &data) == VK_SUCCESS) {
        coloured = scene_drawn(data, TEX * 4, 0);
        vkUnmapMemory(dev, rm);
    }
    check(!failed && coloured > 1000, "Vulkan offscreen frames drawn (quads in the read-back corner)");
    say("INFO Vulkan offscreen: %s frames/s (1280x720, %d frames of 4096 quads)",
        fmt2(OFFSCREEN_FRAMES * 1000.0 / (t1 - t0), a), OFFSCREEN_FRAMES);
    for (int i = 0; i < IN_FLIGHT; i++) vkDestroyFence(dev, fences[i], NULL);
    vkDestroyPipeline(dev, p, NULL);
    free_target(&t);
    vkDestroyBuffer(dev, rb, NULL);
    vkFreeMemory(dev, rm, NULL);
}

/* ---- the driver's own messages ------------------------------------- */

/* Mesa logs through OutputDebugString, which, with no debugger attached,
 * hands each message to whoever owns the DBWIN buffer. Own it, and keep
 * this process's messages as LOG lines (VN_DEBUG=init,result in the
 * environment makes Venus say more). */
static HANDLE dbwin_ready, dbwin_data;
static char *dbwin_buf;

static DWORD WINAPI dbwin_thread(LPVOID unused)
{
    (void)unused;
    DWORD self = GetCurrentProcessId();
    for (;;) {
        SetEvent(dbwin_ready);
        if (WaitForSingleObject(dbwin_data, INFINITE) != WAIT_OBJECT_0) return 0;
        if (*(DWORD *)dbwin_buf != self) continue;
        char line[1000];
        lstrcpynA(line, dbwin_buf + 4, sizeof(line));
        int n = 0;
        while (line[n]) n++;
        while (n && (line[n - 1] == '\n' || line[n - 1] == '\r')) line[--n] = 0;
        if (n) say("LOG %s", line);
    }
}

static void capture_debug_output(void)
{
    dbwin_ready = CreateEventA(NULL, FALSE, FALSE, "DBWIN_BUFFER_READY");
    dbwin_data = CreateEventA(NULL, FALSE, FALSE, "DBWIN_DATA_READY");
    HANDLE map = CreateFileMappingA(INVALID_HANDLE_VALUE, NULL, PAGE_READWRITE, 0, 4096, "DBWIN_BUFFER");
    if (!dbwin_ready || !dbwin_data || !map || GetLastError() == ERROR_ALREADY_EXISTS) {
        say("INFO the driver's messages: not captured (another program reads them)");
        return;
    }
    dbwin_buf = MapViewOfFile(map, FILE_MAP_READ, 0, 0, 4096);
    if (dbwin_buf) CreateThread(NULL, 0, dbwin_thread, NULL, 0, NULL);
}

/* ---- main ----------------------------------------------------------- */

void __stdcall start(void)
{
    const char *missing = NULL;
    open_results("C:\\lyon\\vktest.txt");
    SetProcessDPIAware();
    capture_debug_output();
    char env[256];
    if (GetEnvironmentVariableA("VN_DEBUG", env, sizeof(env))) say("INFO VN_DEBUG=%s", env);
    if (GetEnvironmentVariableA("VN_PERF", env, sizeof(env))) say("INFO VN_PERF=%s", env);
    /* Venus sleeps while it waits, and a sleep lasts a timer tick: 15.6 ms
     * by default, 1 ms in a program that asks, as games usually do. */
    if (GetEnvironmentVariableA("LYON_TIMER_1MS", env, sizeof(env))) {
        HMODULE winmm = LoadLibraryA("winmm.dll");
        typedef UINT(WINAPI * time_begin_period)(UINT);
        time_begin_period tbp = winmm ? (time_begin_period)(void *)GetProcAddress(winmm, "timeBeginPeriod") : NULL;
        say("INFO the timer at 1 ms (timeBeginPeriod): %s", tbp && tbp(1) == 0 ? "yes" : "failed");
    }

    HMODULE loader = LoadLibraryA("vulkan-1.dll");
    check(loader != NULL, "the Vulkan loader (vulkan-1.dll)");
    if (!loader) finish();
    vkGetInstanceProcAddr = (PFN_vkGetInstanceProcAddr)(void *)GetProcAddress(loader, "vkGetInstanceProcAddr");
    VK_GLOBAL(LOAD_I)
    if (missing) { say("INFO missing %s", missing); check(0, "the loader's functions"); finish(); }
    uint32_t lv = 0;
    vkEnumerateInstanceVersion(&lv);
    say("INFO loader: Vulkan %u.%u.%u", VK_API_VERSION_MAJOR(lv), VK_API_VERSION_MINOR(lv), VK_API_VERSION_PATCH(lv));

    n_exts = ARRAYSIZE(exts);
    vkEnumerateInstanceExtensionProperties(NULL, &n_exts, exts);
    int win32 = has_ext(VK_KHR_WIN32_SURFACE_EXTENSION_NAME) && has_ext(VK_KHR_SURFACE_EXTENSION_NAME);
    check(win32, "the instance offers VK_KHR_surface and VK_KHR_win32_surface");

    VkApplicationInfo app = { VK_STRUCTURE_TYPE_APPLICATION_INFO };
    app.pApplicationName = "lyon-vktest"; app.apiVersion = VK_API_VERSION_1_3;
    const char *iext[2] = { VK_KHR_SURFACE_EXTENSION_NAME, VK_KHR_WIN32_SURFACE_EXTENSION_NAME };
    VkInstanceCreateInfo ici = { VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO };
    ici.pApplicationInfo = &app; ici.enabledExtensionCount = win32 ? 2 : 0; ici.ppEnabledExtensionNames = iext;
    VkResult r = vkCreateInstance(&ici, NULL, &inst);
    check(r == VK_SUCCESS, "Vulkan instance");
    if (r != VK_SUCCESS) { say("INFO vkCreateInstance: %s", vk_result(r)); finish(); }
    VK_INSTANCE(LOAD_I)
    /* without the surface extensions, their functions are absent */
    if (missing && win32) { say("INFO missing %s", missing); check(0, "the instance's functions"); finish(); }

    list_devices(&gpu);
    if (!gpu) { check(0, "a Vulkan GPU (not a CPU device)"); finish(); }
    VkPhysicalDeviceDriverProperties drv = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES };
    VkPhysicalDeviceProperties2 props = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2 };
    props.pNext = &drv;
    vkGetPhysicalDeviceProperties2(gpu, &props);
    check(drv.driverID == VK_DRIVER_ID_MESA_VENUS, "the first GPU is Venus (Mesa's virtio-gpu Vulkan driver)");
    uint32_t api = props.properties.apiVersion;
    check(api >= VK_API_VERSION_1_3, "Vulkan 1.3 or newer (DXVK 2 needs it)");

    VkPhysicalDeviceVulkan13Features f13 = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_3_FEATURES };
    VkPhysicalDeviceVulkan12Features f12 = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES };
    f12.pNext = &f13;
    VkPhysicalDeviceFeatures2 f = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2 };
    f.pNext = &f12;
    vkGetPhysicalDeviceFeatures2(gpu, &f);
    vkGetPhysicalDeviceMemoryProperties(gpu, &memprops);
    n_exts = ARRAYSIZE(exts);
    vkEnumerateDeviceExtensionProperties(gpu, NULL, &n_exts, exts);
    report_device(&f12, &f13);
    check(f13.dynamicRendering, "dynamic rendering");

    VkQueueFamilyProperties qf[16];
    uint32_t nq = 16;
    vkGetPhysicalDeviceQueueFamilyProperties(gpu, &nq, qf);
    qfamily = ~0u;
    for (uint32_t i = 0; i < nq; i++)
        if ((qf[i].queueFlags & (VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT)) ==
            (VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT)) { qfamily = i; break; }
    say("INFO %u queue families; graphics and compute on family %u", nq, qfamily);
    if (qfamily == ~0u || !f13.dynamicRendering) { check(0, "a graphics and compute queue"); finish(); }

    /* only what the tests use: dynamic rendering, and the swapchain */
    VkPhysicalDeviceVulkan13Features en13 = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_3_FEATURES };
    en13.dynamicRendering = VK_TRUE;
    float prio = 1.0f;
    VkDeviceQueueCreateInfo qi = { VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO };
    qi.queueFamilyIndex = qfamily; qi.queueCount = 1; qi.pQueuePriorities = &prio;
    const char *dext[1] = { VK_KHR_SWAPCHAIN_EXTENSION_NAME };
    int swapchain = has_ext(VK_KHR_SWAPCHAIN_EXTENSION_NAME);
    VkPhysicalDeviceFeatures en;
    ZERO(en);
    en.textureCompressionBC = f.features.textureCompressionBC; /* the BC mip chain test */
    bc_textures = f.features.textureCompressionBC;
    VkDeviceCreateInfo dci = { VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO };
    dci.pNext = &en13; dci.queueCreateInfoCount = 1; dci.pQueueCreateInfos = &qi;
    dci.pEnabledFeatures = &en;
    dci.enabledExtensionCount = swapchain ? 1 : 0; dci.ppEnabledExtensionNames = dext;
    double c0 = now_ms();
    r = vkCreateDevice(gpu, &dci, NULL, &dev);
    char a[32];
    check(r == VK_SUCCESS, "Vulkan device");
    if (r != VK_SUCCESS) { say("INFO vkCreateDevice: %s", vk_result(r)); finish(); }
    say("INFO vkCreateDevice took %s ms", fmt2(now_ms() - c0, a));
    missing = NULL;
    VK_DEVICE(LOAD_D)
    /* likewise the swapchain's */
    if (missing && swapchain) { say("INFO missing %s", missing); check(0, "the device's functions"); finish(); }
    vkGetDeviceQueue(dev, qfamily, 0, &queue);
    VkCommandPoolCreateInfo cpi = { VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO };
    cpi.flags = VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT; cpi.queueFamilyIndex = qfamily;
    vkCreateCommandPool(dev, &cpi, NULL, &pool);
    VkFenceCreateInfo ofi = { VK_STRUCTURE_TYPE_FENCE_CREATE_INFO };
    vkCreateFence(dev, &ofi, NULL, &one_shot_fence);

    VkPushConstantRange pcr = { VK_SHADER_STAGE_VERTEX_BIT, 0, sizeof(struct consts) };
    VkPipelineLayoutCreateInfo pli = { VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO };
    pli.pushConstantRangeCount = 1; pli.pPushConstantRanges = &pcr;
    vkCreatePipelineLayout(dev, &pli, NULL, &scene_layout);
    vs_full = shader(full_vert, sizeof(full_vert));
    fs_full = shader(full_frag, sizeof(full_frag));
    vs_scene = shader(scene_vert, sizeof(scene_vert));
    fs_scene = shader(scene_frag, sizeof(scene_frag));
    check(vs_full && fs_full && vs_scene && fs_scene, "Vulkan shader modules");

    VkCommandBuffer cb = command_buffer();
    test_fences(cb);
    test_coherency(cb);
    test_drawing(cb);
    test_compute(cb);
    test_bc_mips(cb);
    if (swapchain && win32) test_present();
    else check(0, "VK_KHR_swapchain on the device");
    test_offscreen();

    /* a stuck GPU would hang the teardown: leave it to the exit */
    if (gpu_stuck) finish();
    vkDeviceWaitIdle(dev);
    vkDestroyShaderModule(dev, vs_full, NULL);
    vkDestroyShaderModule(dev, fs_full, NULL);
    vkDestroyShaderModule(dev, vs_scene, NULL);
    vkDestroyShaderModule(dev, fs_scene, NULL);
    vkDestroyPipelineLayout(dev, scene_layout, NULL);
    vkDestroyCommandPool(dev, pool, NULL);
    vkDestroyDevice(dev, NULL);
    vkDestroyInstance(inst, NULL);
    finish();
}

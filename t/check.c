/* Whether the driver beside this file can really work with the graphics chip of this phone.
 *
 * It opens the chip, lets it draw a triangle and calculate, and compares every pixel and every
 * number. The last line is "ready NAME" or "no REASON". It needs nothing but the C library. */
#include <dlfcn.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define VK_NO_PROTOTYPES
#include <vulkan/vulkan.h>

#include "shaders.h"

#define SIDE 256
#define NUMBERS (SIDE * SIDE)
/* The chip has this long for all of it. */
#define SECONDS 20
#define WAIT 10000000000ull

static VkInstance instance;
static VkDevice device;
static PFN_vkGetInstanceProcAddr from_instance;

static void no(const char *why, ...)
{
    va_list args;
    va_start(args, why);
    fputs("no ", stdout);
    vprintf(why, args);
    putchar('\n');
    fflush(stdout);
    /* Not exit(): the driver may hang when it is put away. */
    _exit(1);
}

static void must(VkResult result, const char *what)
{
    if (result != VK_SUCCESS)
        no("%s failed (%d)", what, result);
}

static PFN_vkVoidFunction find(const char *name)
{
    PFN_vkVoidFunction found = from_instance(instance, name);
    if (!found)
        no("%s is missing", name);
    return found;
}
#define CALL(name) ((PFN_##name)find(#name))

struct Memory {
    VkBuffer buffer;
    uint32_t *words;
};

static uint32_t memory_type(VkPhysicalDevice chip, uint32_t fits, VkMemoryPropertyFlags wanted)
{
    VkPhysicalDeviceMemoryProperties has;
    CALL(vkGetPhysicalDeviceMemoryProperties)(chip, &has);
    for (uint32_t i = 0; i < has.memoryTypeCount; i++)
        if ((fits >> i & 1) && (has.memoryTypes[i].propertyFlags & wanted) == wanted)
            return i;
    no("it has no fitting memory");
    return 0;
}

static VkDeviceMemory take(VkPhysicalDevice chip, VkMemoryRequirements needs,
                           VkMemoryPropertyFlags wanted)
{
    VkDeviceMemory memory;
    VkMemoryAllocateInfo info = {
        .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
        .allocationSize = needs.size,
        .memoryTypeIndex = memory_type(chip, needs.memoryTypeBits, wanted),
    };
    must(CALL(vkAllocateMemory)(device, &info, NULL, &memory), "taking memory");
    return memory;
}

static struct Memory readable(VkPhysicalDevice chip, VkBufferUsageFlags usage)
{
    struct Memory made;
    VkMemoryRequirements needs;
    VkBufferCreateInfo info = {
        .sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
        .size = NUMBERS * 4,
        .usage = usage,
    };
    must(CALL(vkCreateBuffer)(device, &info, NULL, &made.buffer), "making a buffer");
    CALL(vkGetBufferMemoryRequirements)(device, made.buffer, &needs);
    VkDeviceMemory memory = take(chip, needs, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT |
                                                  VK_MEMORY_PROPERTY_HOST_COHERENT_BIT);
    must(CALL(vkBindBufferMemory)(device, made.buffer, memory, 0), "using a buffer");
    must(CALL(vkMapMemory)(device, memory, 0, VK_WHOLE_SIZE, 0, (void **)&made.words),
         "reading memory");
    memset(made.words, 0xAB, NUMBERS * 4);
    return made;
}

static VkPipelineShaderStageCreateInfo shader(VkShaderStageFlagBits stage, const uint32_t *code,
                                              size_t size)
{
    VkShaderModule module;
    VkShaderModuleCreateInfo info = {
        .sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
        .codeSize = size,
        .pCode = code,
    };
    must(CALL(vkCreateShaderModule)(device, &info, NULL, &module), "loading a shader");
    return (VkPipelineShaderStageCreateInfo){
        .sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
        .stage = stage,
        .module = module,
        .pName = "main",
    };
}

/* A red triangle over the lower left half of a blue picture. */
static void draw(VkPhysicalDevice chip, VkCommandBuffer commands, VkBuffer into)
{
    const VkFormat format = VK_FORMAT_R8G8B8A8_UNORM;
    VkImage image;
    VkImageView view;
    VkRenderPass pass;
    VkFramebuffer frame;
    VkPipelineLayout layout;
    VkPipeline pipeline;
    VkMemoryRequirements needs;
    VkImageCreateInfo image_info = {
        .sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
        .imageType = VK_IMAGE_TYPE_2D,
        .format = format,
        .extent = {SIDE, SIDE, 1},
        .mipLevels = 1,
        .arrayLayers = 1,
        .samples = VK_SAMPLE_COUNT_1_BIT,
        .usage = VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT,
    };
    must(CALL(vkCreateImage)(device, &image_info, NULL, &image), "making a picture");
    CALL(vkGetImageMemoryRequirements)(device, image, &needs);
    VkDeviceMemory memory = take(chip, needs, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT);
    must(CALL(vkBindImageMemory)(device, image, memory, 0), "using a picture");
    VkImageViewCreateInfo view_info = {
        .sType = VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
        .image = image,
        .viewType = VK_IMAGE_VIEW_TYPE_2D,
        .format = format,
        .subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1},
    };
    must(CALL(vkCreateImageView)(device, &view_info, NULL, &view), "looking at a picture");

    VkAttachmentDescription color = {
        .format = format,
        .samples = VK_SAMPLE_COUNT_1_BIT,
        .loadOp = VK_ATTACHMENT_LOAD_OP_CLEAR,
        .storeOp = VK_ATTACHMENT_STORE_OP_STORE,
        .finalLayout = VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
    };
    VkAttachmentReference first = {0, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL};
    VkSubpassDescription subpass = {
        .pipelineBindPoint = VK_PIPELINE_BIND_POINT_GRAPHICS,
        .colorAttachmentCount = 1,
        .pColorAttachments = &first,
    };
    VkSubpassDependency then_copy = {
        .srcSubpass = 0,
        .dstSubpass = VK_SUBPASS_EXTERNAL,
        .srcStageMask = VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,
        .dstStageMask = VK_PIPELINE_STAGE_TRANSFER_BIT,
        .srcAccessMask = VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT,
        .dstAccessMask = VK_ACCESS_TRANSFER_READ_BIT,
    };
    VkRenderPassCreateInfo pass_info = {
        .sType = VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO,
        .attachmentCount = 1,
        .pAttachments = &color,
        .subpassCount = 1,
        .pSubpasses = &subpass,
        .dependencyCount = 1,
        .pDependencies = &then_copy,
    };
    must(CALL(vkCreateRenderPass)(device, &pass_info, NULL, &pass), "preparing to draw");
    VkFramebufferCreateInfo frame_info = {
        .sType = VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO,
        .renderPass = pass,
        .attachmentCount = 1,
        .pAttachments = &view,
        .width = SIDE,
        .height = SIDE,
        .layers = 1,
    };
    must(CALL(vkCreateFramebuffer)(device, &frame_info, NULL, &frame), "preparing to draw");

    VkPipelineShaderStageCreateInfo stages[] = {
        shader(VK_SHADER_STAGE_VERTEX_BIT, corners, sizeof corners),
        shader(VK_SHADER_STAGE_FRAGMENT_BIT, red, sizeof red),
    };
    VkPipelineVertexInputStateCreateInfo no_input = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO};
    VkPipelineInputAssemblyStateCreateInfo triangles = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,
        .topology = VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST,
    };
    VkViewport all = {0, 0, SIDE, SIDE, 0, 1};
    VkRect2D area = {{0, 0}, {SIDE, SIDE}};
    VkPipelineViewportStateCreateInfo viewport = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO,
        .viewportCount = 1,
        .pViewports = &all,
        .scissorCount = 1,
        .pScissors = &area,
    };
    VkPipelineRasterizationStateCreateInfo fill = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO,
        .lineWidth = 1,
    };
    VkPipelineMultisampleStateCreateInfo single = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO,
        .rasterizationSamples = VK_SAMPLE_COUNT_1_BIT,
    };
    VkPipelineColorBlendAttachmentState write_all = {.colorWriteMask = 15};
    VkPipelineColorBlendStateCreateInfo blend = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,
        .attachmentCount = 1,
        .pAttachments = &write_all,
    };
    VkPipelineLayoutCreateInfo layout_info = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO};
    must(CALL(vkCreatePipelineLayout)(device, &layout_info, NULL, &layout), "preparing to draw");
    VkGraphicsPipelineCreateInfo pipeline_info = {
        .sType = VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,
        .stageCount = 2,
        .pStages = stages,
        .pVertexInputState = &no_input,
        .pInputAssemblyState = &triangles,
        .pViewportState = &viewport,
        .pRasterizationState = &fill,
        .pMultisampleState = &single,
        .pColorBlendState = &blend,
        .layout = layout,
        .renderPass = pass,
    };
    must(CALL(vkCreateGraphicsPipelines)(device, VK_NULL_HANDLE, 1, &pipeline_info, NULL,
                                         &pipeline),
         "preparing to draw");

    VkClearValue blue = {.color = {.float32 = {0, 0, 1, 1}}};
    VkRenderPassBeginInfo begin = {
        .sType = VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO,
        .renderPass = pass,
        .framebuffer = frame,
        .renderArea = area,
        .clearValueCount = 1,
        .pClearValues = &blue,
    };
    CALL(vkCmdBeginRenderPass)(commands, &begin, VK_SUBPASS_CONTENTS_INLINE);
    CALL(vkCmdBindPipeline)(commands, VK_PIPELINE_BIND_POINT_GRAPHICS, pipeline);
    CALL(vkCmdDraw)(commands, 3, 1, 0, 0);
    CALL(vkCmdEndRenderPass)(commands);
    VkBufferImageCopy whole = {
        .imageSubresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1},
        .imageExtent = {SIDE, SIDE, 1},
    };
    CALL(vkCmdCopyImageToBuffer)(commands, image, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, into, 1,
                                 &whole);
}

/* Number i becomes i * i + 7. */
static void calculate(VkCommandBuffer commands, VkBuffer into)
{
    VkDescriptorSetLayout set_layout;
    VkDescriptorPool pool;
    VkDescriptorSet set;
    VkPipelineLayout layout;
    VkPipeline pipeline;
    VkDescriptorSetLayoutBinding binding = {
        .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
        .descriptorCount = 1,
        .stageFlags = VK_SHADER_STAGE_COMPUTE_BIT,
    };
    VkDescriptorSetLayoutCreateInfo set_info = {
        .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
        .bindingCount = 1,
        .pBindings = &binding,
    };
    must(CALL(vkCreateDescriptorSetLayout)(device, &set_info, NULL, &set_layout),
         "preparing to calculate");
    VkDescriptorPoolSize one = {VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1};
    VkDescriptorPoolCreateInfo pool_info = {
        .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
        .maxSets = 1,
        .poolSizeCount = 1,
        .pPoolSizes = &one,
    };
    must(CALL(vkCreateDescriptorPool)(device, &pool_info, NULL, &pool), "preparing to calculate");
    VkDescriptorSetAllocateInfo allocate = {
        .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
        .descriptorPool = pool,
        .descriptorSetCount = 1,
        .pSetLayouts = &set_layout,
    };
    must(CALL(vkAllocateDescriptorSets)(device, &allocate, &set), "preparing to calculate");
    VkDescriptorBufferInfo all = {into, 0, VK_WHOLE_SIZE};
    VkWriteDescriptorSet write = {
        .sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
        .dstSet = set,
        .descriptorCount = 1,
        .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
        .pBufferInfo = &all,
    };
    CALL(vkUpdateDescriptorSets)(device, 1, &write, 0, NULL);
    VkPipelineLayoutCreateInfo layout_info = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
        .setLayoutCount = 1,
        .pSetLayouts = &set_layout,
    };
    must(CALL(vkCreatePipelineLayout)(device, &layout_info, NULL, &layout),
         "preparing to calculate");
    VkComputePipelineCreateInfo info = {
        .sType = VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
        .stage = shader(VK_SHADER_STAGE_COMPUTE_BIT, squares, sizeof squares),
        .layout = layout,
    };
    must(CALL(vkCreateComputePipelines)(device, VK_NULL_HANDLE, 1, &info, NULL, &pipeline),
         "preparing to calculate");
    CALL(vkCmdBindPipeline)(commands, VK_PIPELINE_BIND_POINT_COMPUTE, pipeline);
    CALL(vkCmdBindDescriptorSets)(commands, VK_PIPELINE_BIND_POINT_COMPUTE, layout, 0, 1, &set, 0,
                                  NULL);
    CALL(vkCmdDispatch)(commands, NUMBERS / 64, 1, 1);
}

static void compare(const uint32_t *pixels, const uint32_t *numbers)
{
    for (uint32_t i = 0; i < NUMBERS; i++)
        if (numbers[i] != i * i + 7)
            no("it calculates wrongly");
    for (int y = 0; y < SIDE; y++)
        for (int x = 0; x < SIDE; x++) {
            /* The pixels on the edge itself may be either. */
            if (abs(x - y) < 2)
                continue;
            uint32_t right = x < y ? 0xFF0000FF : 0xFFFF0000;
            if (pixels[y * SIDE + x] != right)
                no("it draws wrongly");
        }
}

int main(int count, char **args)
{
    if (count != 2)
        no("the driver is not named");
    alarm(SECONDS);
    void *driver = dlopen(args[1], RTLD_NOW);
    if (!driver)
        no("the driver does not load: %s", dlerror());
    PFN_vkVoidFunction (*hello)(uint32_t *) = dlsym(driver, "vk_icdNegotiateLoaderICDInterfaceVersion");
    uint32_t version = 5;
    if (hello)
        ((VkResult(*)(uint32_t *))hello)(&version);
    from_instance = (PFN_vkGetInstanceProcAddr)dlsym(driver, "vk_icdGetInstanceProcAddr");
    if (!from_instance)
        no("the driver is not one for Vulkan");

    VkApplicationInfo app = {
        .sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
        .apiVersion = VK_API_VERSION_1_1,
    };
    VkInstanceCreateInfo start = {
        .sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
        .pApplicationInfo = &app,
    };
    must(CALL(vkCreateInstance)(&start, NULL, &instance), "starting the driver");
    uint32_t chips = 1;
    VkPhysicalDevice chip;
    VkResult listed = CALL(vkEnumeratePhysicalDevices)(instance, &chips, &chip);
    if ((listed != VK_SUCCESS && listed != VK_INCOMPLETE) || !chips)
        no("the driver does not know this chip");
    VkPhysicalDeviceProperties about;
    CALL(vkGetPhysicalDeviceProperties)(chip, &about);

    /* Every queue family of such a chip that draws also calculates and copies. */
    float first = 1;
    VkDeviceQueueCreateInfo queue_info = {
        .sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
        .queueCount = 1,
        .pQueuePriorities = &first,
    };
    VkDeviceCreateInfo open = {
        .sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
        .queueCreateInfoCount = 1,
        .pQueueCreateInfos = &queue_info,
    };
    must(CALL(vkCreateDevice)(chip, &open, NULL, &device), "opening the chip");
    VkQueue queue;
    CALL(vkGetDeviceQueue)(device, 0, 0, &queue);

    VkCommandPool pool;
    VkCommandBuffer commands;
    VkCommandPoolCreateInfo pool_info = {.sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO};
    must(CALL(vkCreateCommandPool)(device, &pool_info, NULL, &pool), "preparing the work");
    VkCommandBufferAllocateInfo allocate = {
        .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
        .commandPool = pool,
        .commandBufferCount = 1,
    };
    must(CALL(vkAllocateCommandBuffers)(device, &allocate, &commands), "preparing the work");
    struct Memory pixels = readable(chip, VK_BUFFER_USAGE_TRANSFER_DST_BIT);
    struct Memory numbers = readable(chip, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT);
    VkCommandBufferBeginInfo begin = {.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
    must(CALL(vkBeginCommandBuffer)(commands, &begin), "preparing the work");
    draw(chip, commands, pixels.buffer);
    calculate(commands, numbers.buffer);
    VkMemoryBarrier seen = {
        .sType = VK_STRUCTURE_TYPE_MEMORY_BARRIER,
        .srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT | VK_ACCESS_SHADER_WRITE_BIT,
        .dstAccessMask = VK_ACCESS_HOST_READ_BIT,
    };
    CALL(vkCmdPipelineBarrier)(commands,
                               VK_PIPELINE_STAGE_TRANSFER_BIT | VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,
                               VK_PIPELINE_STAGE_HOST_BIT, 0, 1, &seen, 0, NULL, 0, NULL);
    must(CALL(vkEndCommandBuffer)(commands), "preparing the work");

    VkFence done;
    VkFenceCreateInfo fence = {.sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
    must(CALL(vkCreateFence)(device, &fence, NULL, &done), "preparing the work");
    VkSubmitInfo submit = {
        .sType = VK_STRUCTURE_TYPE_SUBMIT_INFO,
        .commandBufferCount = 1,
        .pCommandBuffers = &commands,
    };
    must(CALL(vkQueueSubmit)(queue, 1, &submit, done), "the work");
    must(CALL(vkWaitForFences)(device, 1, &done, VK_TRUE, WAIT), "the work");
    compare(pixels.words, numbers.words);
    printf("ready %s\n", about.deviceName);
    fflush(stdout);
    _exit(0);
}

#!/usr/bin/env bash
# Changes Mesa makes to the pinned llama.cpp source, shared by the Android build
# and the worker check so both run the same engine.
#
#   patch-engine.sh <llama.cpp directory>
set -euo pipefail
queue="${1:?llama.cpp directory}/tools/server/server-queue.cpp"

# Notice Stop within 20 ms while a prompt is still being read. Upstream only
# looks once a second, which is long enough to seem like a hung worker.
sed -i 's/std::chrono::seconds(timeout)/std::chrono::milliseconds(20)/' "$queue"
grep -q 'std::chrono::milliseconds(20)' "$queue"

# Starting the NPU takes time and memory, so do it only when Mesa asks for it.
npu="$1/ggml/src/ggml-hexagon/ggml-hexagon.cpp"
sed -i 's/^            auto nErr = htpdrv_init();$/            if (!getenv("MESA_NPU")) return NULL;\n&/' "$npu"
grep -q 'if (!getenv("MESA_NPU")) return NULL;' "$npu"

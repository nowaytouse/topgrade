# Verified runtime CPU detection

The `runtime_cpu_detection_allowlist.json` entry is limited to `opencv`, matching
[Homebrew/core at 51e1d0035c9978161739e4e5f9b44b16d6627083](https://github.com/Homebrew/homebrew-core/blob/51e1d0035c9978161739e4e5f9b44b16d6627083/style_exceptions/runtime_cpu_detection_allowlist.json).
OpenCV implements runtime-selected optimized CPU paths; its
[upstream documentation](https://github.com/opencv/opencv/wiki/CPU-optimizations-build-options)
describes `CPU_BASELINE` and `CPU_DISPATCH`. The verified 5.x source at
[fa545b8b327036bce3c3bf862b957407d61a897e](https://github.com/opencv/opencv/blob/fa545b8b327036bce3c3bf862b957407d61a897e/cmake/OpenCVCompilerOptimizations.cmake)
defines the baseline/dispatch configuration and builds dispatched source variants.
The corresponding
[CPU dispatch header](https://github.com/opencv/opencv/blob/fa545b8b327036bce3c3bf862b957407d61a897e/modules/core/include/opencv2/core/cv_cpu_dispatch.h)
selects those implementations through the generated dispatch chain.

The formula retains this upstream dispatch configuration: neither shared nor
static CMake invocation sets `CPU_DISPATCH` empty or disables CPU optimization.
The existing `ENV.runtime_cpu_detection` remains enabled. This is Homebrew's
formula-specific record of verified support; all other formula audit checks remain
active. Revisit this entry if the formula or upstream build disables dispatch.

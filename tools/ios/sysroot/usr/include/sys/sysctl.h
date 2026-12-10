/* Minimal <sys/sysctl.h> for SDK-less arm64 iOS builds (see ../README.txt): what a lift built with
 * BAREMETAL_LIFT_FPCR_AH asks the system (hw.optional.arm.FEAT_AFP). */
#pragma once
#include <stddef.h>
int sysctlbyname(const char *name, void *oldp, size_t *oldlenp, void *newp, size_t newlen);

#pragma once

#include <stdbool.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct ClusterModelHandle ClusterModelHandle;

ClusterModelHandle *cluster_model_create(void);
bool cluster_model_update(
    ClusterModelHandle *handle,
    const char *feed_status,
    const char *adapter,
    const char *details,
    const char *capabilities,
    const char *speed,
    const char *door,
    bool door_open,
    const char *rpm,
    const char *driver_lock
);
int cluster_run_qt(int argc, char **argv, ClusterModelHandle *handle);
void cluster_model_destroy(ClusterModelHandle *handle);

#ifdef __cplusplus
}
#endif

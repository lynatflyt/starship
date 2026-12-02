#pragma once

#include <stdbool.h>
#include <stddef.h>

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
    double speed_kmh,
    bool speed_valid,
    bool speed_stale,
    const char *door,
    bool door_open,
    const char *rpm,
    const char *driver_lock
);
bool cluster_model_set_widget_active(ClusterModelHandle *handle, bool active);
int cluster_run_qt(
    int argc,
    char **argv,
    ClusterModelHandle *handle,
    const unsigned char *qml_data,
    size_t qml_len,
    const unsigned char *font_data,
    size_t font_len
);
void cluster_model_destroy(ClusterModelHandle *handle);

#ifdef __cplusplus
}
#endif

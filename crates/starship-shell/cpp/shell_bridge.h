#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct ClusterModelHandle ClusterModelHandle;
typedef void (*ClusterSlotGeometryFn)(
    void *ctx,
    uint32_t logical_width,
    uint32_t logical_height,
    uint16_t scale_x100
);

ClusterModelHandle *cluster_model_create(void);
void cluster_model_set_geometry_callback(
    ClusterModelHandle *handle,
    ClusterSlotGeometryFn cb,
    void *ctx
);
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
bool cluster_model_set_widget_idle(ClusterModelHandle *handle);
bool cluster_model_set_widget_card(
    ClusterModelHandle *handle,
    const char *widget_id,
    const char *card_kind,
    const char *card_json
);
bool cluster_model_set_widget_frame(
    ClusterModelHandle *handle,
    const char *widget_id,
    uint32_t width,
    uint32_t height,
    uint8_t format,
    const unsigned char *data,
    size_t data_len
);
bool cluster_validate_encoded_frame_header(
    uint32_t width,
    uint32_t height,
    uint8_t format,
    const unsigned char *data,
    size_t data_len
);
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

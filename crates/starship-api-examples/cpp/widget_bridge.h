#pragma once

#include <stdbool.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct WidgetModelHandle WidgetModelHandle;
typedef void (*WidgetReadyCallback)(void *ctx);

WidgetModelHandle *widget_model_create(void);
bool widget_model_update(
    WidgetModelHandle *handle,
    const char *title,
    const char *subtitle,
    const char *maneuver,
    const char *arrow,
    const char *distance_text,
    const char *accent_color,
    const char *status_text,
    unsigned long long nav_seq,
    unsigned long long heartbeat_seq,
    unsigned long long asset_chunks,
    unsigned long long asset_bytes
);
void widget_request_quit(WidgetModelHandle *handle);
int widget_run_qt(
    int argc,
    char **argv,
    WidgetModelHandle *handle,
    WidgetReadyCallback on_ready,
    void *ready_ctx
);
void widget_model_destroy(WidgetModelHandle *handle);

#ifdef __cplusplus
}
#endif

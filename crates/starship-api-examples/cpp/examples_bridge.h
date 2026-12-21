#pragma once

#include <stdbool.h>
#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

char *examples_poll_snapshot_json(void *ctx);
bool examples_send_command_json(void *ctx, const char *json_cmd, char **out_err);
void examples_free_string(char *ptr);
bool examples_encode_jpeg_rgba(
    const uint8_t *rgba,
    uint32_t width,
    uint32_t height,
    int quality,
    uint8_t **out_buf,
    size_t *out_len
);
void examples_free_bytes(uint8_t *ptr);
int examples_run_qt(
    int argc,
    char **argv,
    void *ctx,
    const char *fallback_qml,
    size_t fallback_qml_len
);

#ifdef __cplusplus
}
#endif

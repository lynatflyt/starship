#pragma once

#include <stdbool.h>
#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

char *examples_poll_snapshot_json(void *ctx);
bool examples_send_command_json(void *ctx, const char *json_cmd, char **out_err);
void examples_free_string(char *ptr);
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

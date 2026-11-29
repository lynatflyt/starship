#pragma once

#include <stdbool.h>

#ifdef __cplusplus
extern "C" {
#endif

char *bench_poll_snapshot_json(void *ctx);
bool bench_send_command_json(void *ctx, const char *json_cmd, char **out_err);
void bench_free_string(char *ptr);
int bench_run_qt(int argc, char **argv, void *ctx);

#ifdef __cplusplus
}
#endif

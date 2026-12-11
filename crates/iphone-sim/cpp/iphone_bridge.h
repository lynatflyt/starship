#pragma once

#include <stdbool.h>

#ifdef __cplusplus
extern "C" {
#endif

char *iphone_bench_poll_snapshot_json(void *ctx);
bool iphone_bench_send_command_json(void *ctx, const char *json_cmd, char **out_detail);
void iphone_bench_free_string(char *ptr);
int iphone_bench_run_qt(int argc, char **argv, void *ctx);

#ifdef __cplusplus
}
#endif

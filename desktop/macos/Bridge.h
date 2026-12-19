#pragma once
#include <stdint.h>
#include <libproc.h>
#ifdef __cplusplus
extern "C" {
#endif
// UTF-8 JSON, NUL terminated. Release each non-null reply exactly once.
char *e1_call(const char *request);
void e1_free(char *reply);
// The lifetime of the observer is the process. It must enqueue a refresh
// asynchronously and never call e1_call on the notifying worker thread.
typedef void (*E1InputObserver)(void);
void e1_observe_input(E1InputObserver callback);
// These symbols are linked only by the explicitly enabled local voice build.
void e1_voice_input_log(uint8_t event);
uint64_t e1_voice_demand_open(void);
void e1_voice_demand_discard(uint64_t token);
void e1_voice_log_flush(void);
// The callback must copy the address immediately and owns the socket.
typedef void (*E1BluetoothConnect)(int32_t fd, const char *address);
void e1_register_bluetooth(E1BluetoothConnect callback);
void e1_register_bluetooth_keys(E1BluetoothConnect callback);
#ifdef __cplusplus
}
#endif

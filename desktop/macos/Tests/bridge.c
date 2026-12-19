#include "../Bridge.h"
#include <assert.h>
#include <string.h>

static void on_input_change(void) { }

int main(void) {
    e1_observe_input(on_input_change);
    char *bad = e1_call(NULL);
    assert(bad && strstr(bad, "\"error\""));
    e1_free(bad);
    bad = e1_call("{\"action\":\"shell\"}");
    assert(bad && strstr(bad, "\"error\""));
    e1_free(bad);
    char *state = e1_call("{\"action\":\"status\"}");
    assert(state && strstr(state, "\"archive\"") && strstr(state, "\"microphone\""));
    assert(!strstr(state, "tlsCaDer") && !strstr(state, "\"token\":") && !strstr(state, "fingerprint"));
    // Physical keys only send shortcuts. Invalid updates must never touch preferences.
    if (!strstr(state, "\"4\":\"shortcut\"") || !strstr(state, "\"2\":\"shortcut\"") ||
        !strstr(state, "\"3\":\"shortcut\"") ||
        !strstr(state, "\"5\":\"none\"") || !strstr(state, "\"6\":\"none\"")) return 45;
    if (!strstr(state, "\"adbStatus\":\"unchecked\"")) return 46;
    e1_free(state);
    bad = e1_call("{\"action\":\"setVoiceShortcuts\",\"toggle\":{\"key\":63,\"modifiers\":[]},\"hold\":{\"key\":63,\"modifiers\":[]},\"stop\":{\"key\":36,\"modifiers\":[]}}");
    if (!bad || !strstr(bad, "\"error\"") || strstr(bad, "请求参数无效")) return 47;
    e1_free(bad);
    // A late UI task must not re-arm capture after the screen goes to sleep.
    state = e1_call("{\"action\":\"suspendInputs\"}");
    if (!state || !strstr(state, "\"microphone\"")) return 41;
    e1_free(state);
    state = e1_call("{\"action\":\"micDemand\",\"active\":true}");
    if (!state || !strstr(state, "\"error\"")) return 43;
    e1_free(state);
    state = e1_call("{\"action\":\"micDemand\",\"active\":false}");
    if (!state || !strstr(state, "\"microphone\"")) return 44;
    e1_free(state);
    state = e1_call("{\"action\":\"resumeInputs\"}");
    if (!state || !strstr(state, "\"microphone\"") || !strstr(state, "\"active\":false")) return 42;
    e1_free(state);
    e1_free(NULL);
    return 0;
}

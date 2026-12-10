#include "quickjs.h"

#include <stdio.h>
#include <stdlib.h>

static JSRuntime *runtime;
static JSContext *context;
static JSValue function;

static void fail(const char *message) {
    fprintf(stderr, "native hybrid: %s\n", message);
    exit(EXIT_FAILURE);
}

static void fail_js(void) {
    JSValue error = JS_GetException(context);
    const char *text = JS_ToCString(context, error);
    fprintf(stderr, "native hybrid: %s\n", text ? text : "QuickJS exception");
    JS_FreeCString(context, text);
    JS_FreeValue(context, error);
    exit(EXIT_FAILURE);
}

static void close_runtime(void) {
    JS_FreeValue(context, function);
    JS_FreeContext(context);
    JS_FreeRuntime(runtime);
}

static void open_runtime(void) {
    runtime = JS_NewRuntime();
    if (!runtime) fail("cannot create QuickJS runtime");
    context = JS_NewContext(runtime);
    if (!context) {
        JS_FreeRuntime(runtime);
        fail("cannot create QuickJS context");
    }
    function = JS_UNDEFINED;
    atexit(close_runtime);
    if (getenv("TRACE_QUICKJS_INIT")) fputs("quickjs:init\n", stderr);
}

void compile_dynamic(const unsigned char *body, size_t length) {
    if (!context) open_runtime();
    JSValue global = JS_GetGlobalObject(context);
    JSValue ctor = JS_GetPropertyStr(context, global, "Function");
    JSValue args[] = {
        JS_NewString(context, "x"),
        JS_NewStringLen(context, length ? (const char *)body : "", length),
    };
    JSValue next = JS_CallConstructor(context, ctor, 2, args);
    JS_FreeValue(context, args[1]);
    JS_FreeValue(context, args[0]);
    JS_FreeValue(context, ctor);
    JS_FreeValue(context, global);
    if (JS_IsException(next)) fail_js();
    JS_FreeValue(context, function);
    function = next;
}

double dynamic_number(double input) {
    if (!context) fail("dynamic body has not been compiled");
    JSValue arg = JS_NewFloat64(context, input);
    JSValue result = JS_Call(context, function, JS_UNDEFINED, 1, &arg);
    if (JS_IsException(result)) fail_js();
    if (!JS_IsNumber(result)) {
        JS_FreeValue(context, result);
        fail("expected numeric result");
    }
    double value;
    JS_ToFloat64(context, &value, result);
    JS_FreeValue(context, result);
    return value;
}

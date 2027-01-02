/* ty_io.h — files and the console, as crates/stdlib/src/std/io/ declares them */

#ifndef TY_IO_H
#define TY_IO_H

#include <stdint.h>
#include <stddef.h>
#include "ty_io_backend.h"
#include "ty_mem.h"

#ifdef __cplusplus
extern "C" {
#endif

/* Neither holds anything: a task prints from its own buffer, and what was read
 * ahead belongs to the program. */
typedef struct TyStdout TyStdout;
typedef struct TyStdin  TyStdin;

TyStdout* ty_stdout_new(SlabArena* arena);
Buf*      ty_stdout_getbuf(SlabArena* arena, TyStdout* h);
void      ty_stdout_flush(SlabArena* arena, TyStdout* h);
TyStdin*  ty_stdin_new(SlabArena* arena);
/* Without its '\n'. shortcut: "" at the end too, give an Option to tell it from an empty line. */
TyStr*    ty_stdin_read_line(SlabArena* arena, TyStdin* h);

void ty_out_write(Buf* b); /* prints and empties it */
void ty_program_end(int32_t code);

/* Return the bytes transferred, or -1. */
int64_t ty_sys_write(int fd, const char* buf, size_t len);
int64_t ty_sys_read (int fd, char* buf, size_t len);

typedef struct TyFile {
    TyHandle handle;
    int fd;
    int closed;
#ifdef _WIN32
    int64_t pos; /* a file opened for overlapped use has no position of its own */
#endif
    int     regular; /* POSIX: a file on a disk, not a pipe or a terminal */
} TyFile;

typedef enum {
    TY_MODE_READ = 0,
    TY_MODE_WRITE = 1,
    TY_MODE_APPEND = 2,
    TY_MODE_READ_WRITE = 3,
    TY_MODE_CREATE = 4,
} TyMode;

/* See ty_net.h for the layout. */
typedef struct { int32_t tag; TyFile* ok; int32_t err; } TyResult_File_i32;
typedef struct { int32_t tag; int32_t ok; int32_t err; } TyResult_i32;
typedef struct { int32_t tag; int64_t value; int32_t err; } TyResult_i64_i32;
typedef struct { int32_t tag; struct Buf* value; int32_t err; } TyResult_Buf_i32;

/* Reads at most `max` bytes with `op`, a READ of a file or socket. Err(0) at the end:
 * of the file, or because the other side closed. */
void ty_io_read_buf(void* task, TyIoOp op, int64_t max, TyResult_Buf_i32* out);

void __ty_rt__fs__open(void* task, TyStr* path, TyMode mode, TyResult_File_i32* out);
void __ty_rt__File__close(void* task, TyFile* self);
void __ty_rt__File__read(void* task, TyFile* self, char* buf, int32_t cap, TyResult_i32* out);
void __ty_rt__File__read_buf(void* task, TyFile* self, int64_t max, TyResult_Buf_i32* out);
void __ty_rt__File__write(void* task, TyFile* self, TyStr* content, TyResult_i32* out);
void __ty_rt__File__seek(void* task, TyFile* self, int64_t offset, int32_t whence, TyResult_i64_i32* out);

#ifdef __cplusplus
}
#endif

#endif /* TY_IO_H */

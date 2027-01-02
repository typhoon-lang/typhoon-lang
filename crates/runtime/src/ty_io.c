/* ty_io.c — files and the console, see ty_io.h */

#include <stdint.h>
#include <stddef.h>
#include <string.h>
#include <stdlib.h>
#include <errno.h>
#include <fcntl.h>
#include "platform.h"
#include "ty_io.h"
#include "ty_mem.h"
#include "ty_io_backend.h"
#ifdef _WIN32
#  include <io.h>
#else
#  include <sys/stat.h>
#endif

/* ── files ───────────────────────────────────────────────────────────────── */

#ifdef _WIN32
static void file_close(int fd) { _close(fd); }

/* Returns an fd, or -1 and *err. */
static int file_open(const char* path, TyMode mode, int32_t* err) {
    DWORD access = GENERIC_READ, creation = OPEN_EXISTING;
    switch (mode) {
        case TY_MODE_WRITE:      access = GENERIC_WRITE; creation = CREATE_ALWAYS; break;
        case TY_MODE_APPEND:     access = GENERIC_WRITE; creation = OPEN_ALWAYS; break;
        case TY_MODE_READ_WRITE: access = GENERIC_READ | GENERIC_WRITE; break;
        case TY_MODE_CREATE:     access = GENERIC_READ | GENERIC_WRITE; creation = CREATE_ALWAYS; break;
        default: break;
    }
    HANDLE h = CreateFileA(path, access, FILE_SHARE_READ | FILE_SHARE_WRITE,
                           NULL, creation, FILE_FLAG_OVERLAPPED | FILE_ATTRIBUTE_NORMAL, NULL);
    if (h == INVALID_HANDLE_VALUE) {
        *err = (int32_t)GetLastError();
        return -1;
    }
    int fd = _open_osfhandle((intptr_t)h, _O_BINARY | (access == GENERIC_READ ? _O_RDONLY : _O_RDWR));
    if (fd < 0) {
        *err = errno;
        CloseHandle(h);
    }
    return fd;
}
#else
static void file_close(int fd) { close(fd); }

static int file_open(const char* path, TyMode mode, int32_t* err) {
    int flags = O_RDONLY;
    switch (mode) {
        case TY_MODE_WRITE:      flags = O_WRONLY | O_CREAT | O_TRUNC; break;
        case TY_MODE_APPEND:     flags = O_WRONLY | O_CREAT | O_APPEND; break;
        case TY_MODE_READ_WRITE: flags = O_RDWR; break;
        case TY_MODE_CREATE:     flags = O_RDWR | O_CREAT | O_TRUNC; break;
        default: break;
    }
    int fd = open(path, flags, 0644);
    if (fd < 0) *err = errno;
    return fd;
}
#endif

static void release_file(void* file) {
    TyFile* f = (TyFile*)file;
    f->handle.owner = NULL;
    if (f->closed) free(f);
    else __ty_rt__File__close(NULL, f);
}

void __ty_rt__fs__open(void* task, TyStr* path, TyMode mode, TyResult_File_i32* out) {
    out->tag = 1;
    out->ok = NULL;
    int fd = file_open(path->ptr, mode, &out->err); /* every Str is followed by a '\0' */
    if (fd < 0) return;
    TyFile* f = (TyFile*)calloc(1, sizeof(TyFile));
    if (!f) {
        file_close(fd);
        out->err = -1;
        return;
    }
    f->fd = fd;
#ifndef _WIN32
    struct stat st;
    f->regular = fstat(fd, &st) == 0 && S_ISREG(st.st_mode);
#endif
    ty_handle_own((SlabArena*)task, release_file, f);
    out->tag = out->err = 0;
    out->ok = f;
}

void __ty_rt__File__close(void* task, TyFile* self) {
    (void)task;
    TY_ASSERT(!self->closed, "File__close called twice — liveness checker bug");
    if (self->closed) return;
    self->closed = 1;
    file_close(self->fd);
    self->fd = -1;
    if (!self->handle.owner) free(self);
}

static void file_run(TyFile* self, int type, char* buf, int32_t len, TyResult_i32* out) {
    TyIoOp op = { .type = type, .fd = self->fd, .buf = buf, .len = (size_t)len, .file = self };
    int64_t n = ty_io_run(&op);
    out->tag = n < 0;
    out->ok = n < 0 ? 0 : (int32_t)n;
    out->err = n < 0 ? (int32_t)-n : 0;
}

void __ty_rt__File__read(void* task, TyFile* self, char* buf, int32_t cap, TyResult_i32* out) {
    (void)task;
    file_run(self, TY_IO_OP_READ, buf, cap, out);
}

/* Only what arrived takes memory in the task, not `max`, and a task that waits holds
 * no more than MAX_READ. */
#define MAX_READ (1 << 20)
void ty_io_read_buf(void* task, TyIoOp op, int64_t max, TyResult_Buf_i32* out) {
    out->tag = 1;
    out->value = NULL;
    out->err = -3;
    op.len = max < 1 ? 1 : max > MAX_READ ? MAX_READ : (size_t)max;
    op.buf = malloc(op.len);
    if (!op.buf) return;
    int64_t n = ty_io_run(&op);
    if (n > 0) {
        out->tag = 0;
        out->value = ty_buf_from((SlabArena*)task, (const char*)op.buf, n);
    }
    out->err = n < 0 ? (int32_t)-n : 0;
    free(op.buf);
}

void __ty_rt__File__read_buf(void* task, TyFile* self, int64_t max, TyResult_Buf_i32* out) {
    TyIoOp op = { .type = TY_IO_OP_READ, .fd = self->fd, .file = self };
    ty_io_read_buf(task, op, max, out);
}

void __ty_rt__File__write(void* task, TyFile* self, TyStr* content, TyResult_i32* out) {
    (void)task;
    file_run(self, TY_IO_OP_WRITE, content->ptr, content->len, out);
}

void __ty_rt__File__seek(void* task, TyFile* self, int64_t offset, int32_t whence, TyResult_i64_i32* out) {
    (void)task;
    out->tag = 1;
    out->value = 0;
#ifdef _WIN32
    LARGE_INTEGER to, pos;
    to.QuadPart = offset;
    if (!SetFilePointerEx((HANDLE)_get_osfhandle(self->fd), to, &pos, (DWORD)whence)) {
        out->err = (int32_t)GetLastError();
        return;
    }
    out->value = self->pos = pos.QuadPart;
#else
    off_t pos = lseek(self->fd, (off_t)offset, whence);
    if (pos < 0) {
        out->err = errno;
        return;
    }
    out->value = (int64_t)pos;
#endif
    out->tag = out->err = 0;
}

/* ── printing ────────────────────────────────────────────────────────────── */

struct TyStdout { char unused; };

TyStdout* ty_stdout_new(SlabArena* arena) {
    (void)arena;
    static TyStdout the_stdout;
    return &the_stdout;
}

Buf* ty_stdout_getbuf(SlabArena* arena, TyStdout* h) {
    (void)h;
    return slab_arena_out(arena);
}

void ty_stdout_flush(SlabArena* arena, TyStdout* h) {
    (void)h;
    ty_out_write(slab_arena_out(arena));
}

static TyMutex out_lock = TY_MUTEX_INIT;

/* Writes all of it, with nothing from another task in between. */
void ty_out_write(Buf* b) {
    if (b->len == 0) return;
    ty_mutex_lock(&out_lock);
    for (int64_t done = 0; done < b->len;) {
        int64_t n = ty_sys_write(1, b->data + done, (size_t)(b->len - done));
        if (n <= 0) break;
        done += n;
    }
    ty_mutex_unlock(&out_lock);
    b->len = 0;
    b->data[0] = '\0';
}

/* `main` returned: other tasks stop where they are, but not halfway a line. */
void ty_program_end(int32_t code) {
    ty_mutex_lock(&out_lock);
    _exit(code);
}

/* ── reading lines ───────────────────────────────────────────────────────── */

#define STDIN_CHUNK 4096

struct TyStdin {
    char* data; /* read from fd 0; what follows `pos` is not consumed yet */
    int64_t pos, len, cap;
    int eof;
};

TyStdin* ty_stdin_new(SlabArena* arena) {
    (void)arena;
    static TyStdin the_stdin;
    return &the_stdin;
}

/* Returns 0 when there is no more. */
static int stdin_fill(TyStdin* h) {
    if (h->pos > 0) {
        memmove(h->data, h->data + h->pos, (size_t)(h->len - h->pos));
        h->len -= h->pos;
        h->pos = 0;
    }
    if (h->cap - h->len < STDIN_CHUNK) {
        h->cap = 2 * h->cap + STDIN_CHUNK;
        h->data = (char*)realloc(h->data, (size_t)h->cap);
        if (!h->data) abort();
    }
    int64_t got = ty_sys_read(0, h->data + h->len, STDIN_CHUNK);
    h->eof = got <= 0;
    if (got > 0) h->len += got;
    return !h->eof;
}

TyStr* ty_stdin_read_line(SlabArena* arena, TyStdin* h) {
    static TyMutex lock = TY_MUTEX_INIT;
    ty_mutex_lock(&lock);
    int64_t looked = 0; /* so many bytes after `pos` are not a '\n' */
    char* end = NULL;
    while (!(end = h->len > h->pos + looked
                 ? (char*)memchr(h->data + h->pos + looked, '\n', (size_t)(h->len - h->pos - looked)) : NULL)) {
        looked = h->len - h->pos;
        if (h->eof || !stdin_fill(h)) break;
    }
    int64_t len = end ? end - (h->data + h->pos) : h->len - h->pos;
    Buf* line = ty_buf_from(arena, h->data + h->pos, len);
    h->pos += len + (end != NULL);
    ty_mutex_unlock(&lock);
    return ty_buf_into_str(arena, line);
}

/* ── system calls ────────────────────────────────────────────────────────── */

#ifdef _WIN32
int64_t ty_sys_write(int fd, const char* buf, size_t len) {
    if (len == 0) return 0;
    /* Not _write(): it turns every \n into \r\n. */
    HANDLE h = fd == 1 || fd == 2 ? GetStdHandle(fd == 1 ? STD_OUTPUT_HANDLE : STD_ERROR_HANDLE) : NULL;
    DWORD mode = 0, written = 0;
    if (h && GetConsoleMode(h, &mode))
        return WriteConsoleA(h, buf, (DWORD)len, &written, NULL) ? (int64_t)written : -1;
    h = (HANDLE)_get_osfhandle(fd);
    if (h == INVALID_HANDLE_VALUE) return -1;
    return WriteFile(h, buf, (DWORD)len, &written, NULL) ? (int64_t)written : -1;
}

int64_t ty_sys_read(int fd, char* buf, size_t len) {
    if (len == 0) return 0;
    HANDLE h = fd == 0 ? GetStdHandle(STD_INPUT_HANDLE) : NULL;
    DWORD mode = 0, got = 0;
    if (h && GetConsoleMode(h, &mode))
        return ReadConsoleA(h, buf, (DWORD)len, &got, NULL) ? (int64_t)got : -1;
    if (fd <= 2) return _read(fd, buf, (unsigned int)len);
    h = (HANDLE)_get_osfhandle(fd);
    if (h == INVALID_HANDLE_VALUE) return -1;
    return ReadFile(h, buf, (DWORD)len, &got, NULL) ? (int64_t)got : -1;
}
#else
int64_t ty_sys_write(int fd, const char* buf, size_t len) {
    ssize_t n;
    do { n = write(fd, buf, len); } while (n < 0 && errno == EINTR);
    return (int64_t)n;
}

int64_t ty_sys_read(int fd, char* buf, size_t len) {
    ssize_t n;
    do { n = read(fd, buf, len); } while (n < 0 && errno == EINTR);
    return (int64_t)n;
}
#endif

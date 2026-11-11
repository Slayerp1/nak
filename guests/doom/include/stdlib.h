#ifndef NAK_STDLIB_H
#define NAK_STDLIB_H
#include <stddef.h>
void *malloc(size_t size);
void *calloc(size_t count, size_t size);
void *realloc(void *ptr, size_t size);
void free(void *ptr);
void exit(int status) __attribute__((noreturn));
int atoi(const char *s);
double atof(const char *s);
int abs(int x);
int system(const char *cmd);
#endif

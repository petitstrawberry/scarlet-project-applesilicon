// SPDX-License-Identifier: MIT
// A genuine libc extension used by Mesa VTN's symbol mangler. The installed
// Scarlet C runtime provides strcpy but not stpcpy. This private compiler
// closure supplies the standard copy-and-return-the-final-NUL operation.
char *stpcpy(char *restrict destination, const char *restrict source);
__attribute__((visibility("hidden")))
char *stpcpy(char *restrict destination, const char *restrict source) {
    while ((*destination = *source) != '\0') {
        ++destination;
        ++source;
    }
    return destination;
}

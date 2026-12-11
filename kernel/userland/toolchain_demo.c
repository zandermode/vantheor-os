// The program the in-repo toolchain compiles at kernel build time.
//
// Only the subset crates/vacc implements is used here: ints, char pointers,
// string literals, user functions with a prototype, while loops, if, calls and
// the two syscall builtins. The kernel runs this image through the normal
// process scheduler, so its output is the toolchain's end-to-end evidence.

int write(int fd, char *buffer, int length);
void exit(int status);

int length_of(char *text);

int length_of(char *text) {
    int length = 0;
    while (text[length] != 0) {
        length = length + 1;
    }
    return length;
}

int main() {
    char *hello = "VANTHEOR toolchain: hello from C\n";
    write(1, hello, length_of(hello));
    int total = 0;
    int index = 1;
    while (index <= 10) {
        total = total + index;
        index = index + 1;
    }
    if (total == 55) {
        char *proof = "VANTHEOR toolchain: loop sum=55\n";
        write(1, proof, length_of(proof));
    }
    exit(0);
}

/* Resolve the installed launcher even when invoked through ~/.local/bin. */
#include <limits.h>
#include <mach-o/dyld.h>
#include <mach-o/loader.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

int main(int argc, char **argv) {
  char executable[PATH_MAX], directory[PATH_MAX];
  uint32_t size = sizeof(executable);
  if (_NSGetExecutablePath(executable, &size) || !realpath(executable, directory)) {
    fputs("node_repl: cannot resolve launcher\n", stderr);
    return 126;
  }
  *strrchr(directory, '/') = '\0';

  char node[PATH_MAX], host[PATH_MAX];
  if (snprintf(node, sizeof(node), "%s/node", directory) >= PATH_MAX ||
      snprintf(host, sizeof(host), "%s/../lib/node_repl/cli.js", directory) >= PATH_MAX) {
    fputs("node_repl: installation path too long\n", stderr);
    return 126;
  }

  /* An Intel binary could otherwise silently launch under Rosetta. */
  struct mach_header_64 header;
  FILE *file = fopen(node, "rb");
  if (!file || fread(&header, sizeof(header), 1, file) != 1 ||
      header.magic != MH_MAGIC_64 || header.cputype != CPU_TYPE_ARM64 ||
      header.filetype != MH_EXECUTE || access(node, X_OK)) {
    fputs("node_repl: missing or incompatible bundled darwin-arm64 Node\n", stderr);
    return 126;
  }
  fclose(file);
  if (access(host, R_OK)) {
    perror("node_repl: missing bundled host");
    return 126;
  }

  char **args = calloc((size_t)argc + 2, sizeof(*args));
  if (!args) return 126;
  args[0] = node;
  args[1] = host;
  for (int i = 1; i < argc; ++i) args[i + 1] = argv[i];
  execv(node, args);
  perror("node_repl: bundled Node exec failed");
  return 127;
}

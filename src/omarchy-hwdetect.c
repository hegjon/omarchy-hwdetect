// omarchy-hwdetect: match the machine's hardware against declarative rules and
// install the packages and enable the services those rules name.
//
// Detection reads sysfs only: every device's modalias (the same strings the
// kernel and udev use to pick drivers), DMI attributes, the CPU modalias, the
// device-tree compatible list and power supplies. Nothing is spawned to detect
// hardware and no PCI config space is read, so runtime-suspended devices stay
// asleep. Packages and services are then handled with one pacman call and one
// systemctl call.
//
// Targets Omarchy >= 4.6 on Linux >= 7.3. Depends on libc only.

#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <fnmatch.h>
#include <getopt.h>
#include <glob.h>
#include <limits.h>
#include <spawn.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/utsname.h>
#include <sys/wait.h>
#include <unistd.h>

#define VERSION "0.1.0"

#define MAX_CONDS 16
#define MAX_ITEMS 24

extern char **environ;

// ---------------------------------------------------------------- utilities

static void die(const char *fmt, ...) {
  va_list ap;
  va_start(ap, fmt);
  fputs("omarchy-hwdetect: ", stderr);
  vfprintf(stderr, fmt, ap);
  fputc('\n', stderr);
  va_end(ap);
  exit(1);
}

static void *xrealloc(void *p, size_t n) {
  p = realloc(p, n);
  if (!p) die("out of memory");
  return p;
}

static char *xstrdup(const char *s) {
  char *d = strdup(s);
  if (!d) die("out of memory");
  return d;
}

static char *trim(char *s) {
  while (*s == ' ' || *s == '\t') s++;
  char *e = s + strlen(s);
  while (e > s && (e[-1] == ' ' || e[-1] == '\t' || e[-1] == '\n' || e[-1] == '\r')) e--;
  *e = '\0';
  return s;
}

// Read a small sysfs/proc file into buf (NUL-terminated, trailing newline
// stripped). Returns length or -1.
static ssize_t read_small(const char *path, char *buf, size_t size) {
  int fd = open(path, O_RDONLY | O_CLOEXEC);
  if (fd < 0) return -1;
  ssize_t n = read(fd, buf, size - 1);
  close(fd);
  if (n < 0) return -1;
  while (n > 0 && buf[n - 1] == '\n') n--;
  buf[n] = '\0';
  return n;
}

typedef struct {
  char **v;
  size_t n, cap;
} strvec;

static void sv_push(strvec *sv, const char *s) {
  if (sv->n == sv->cap) {
    sv->cap = sv->cap ? sv->cap * 2 : 64;
    sv->v = xrealloc(sv->v, sv->cap * sizeof(char *));
  }
  sv->v[sv->n++] = xstrdup(s);
}

static bool sv_has(const strvec *sv, const char *s) {
  for (size_t i = 0; i < sv->n; i++)
    if (strcmp(sv->v[i], s) == 0) return true;
  return false;
}

static void sv_push_unique(strvec *sv, const char *s) {
  if (!sv_has(sv, s)) sv_push(sv, s);
}

static int cmpstr(const void *a, const void *b) {
  return strcmp(*(char *const *)a, *(char *const *)b);
}

// ------------------------------------------------------------------ options

static struct {
  bool dry_run;
  bool udev;
  bool verbose;
  bool list_packages;
  const char *root;   // target root for pacman db, systemd units and rules
  const char *sysfs;  // sysfs mount, overridable for tests
  strvec rule_dirs;
} opt = {.root = "/", .sysfs = "/sys"};

static char root_prefix[PATH_MAX];  // "" when root is "/"

static void root_path(char *out, size_t size, const char *path) {
  snprintf(out, size, "%s%s", root_prefix, path);
}

// Map an absolute /sys path onto --sysfs so fixtures can stand in for sysfs.
static void sys_path(char *out, size_t size, const char *path) {
  if (strncmp(path, "/sys/", 5) == 0)
    snprintf(out, size, "%s/%s", opt.sysfs, path + 5);
  else
    snprintf(out, size, "%s", path);
}

// -------------------------------------------------------------------- rules

typedef struct {
  char key[32];
  char *value;
  bool negate;
} cond;

typedef struct {
  char *name;
  char *description;
  char *file;
  int line;
  cond conds[MAX_CONDS];
  int nconds;
  char *packages[MAX_ITEMS];
  int npackages;
  char *services[MAX_ITEMS];
  int nservices;
  const char *failed;  // first condition that did not hold (for -v)
  bool matched;
} rule;

static rule *rules;
static size_t nrules;

static bool is_device_key(const char *key) {
  return strcmp(key, "modalias") == 0 || strcmp(key, "pci") == 0;
}

static const char *const known_keys[] = {
    "modalias", "pci",     "dmi.*",   "cpu.vendor", "cpu.family", "cpu.model",
    "arch",     "battery", "exists",  "compatible", "installed",  "rule",       NULL};

static bool known_key(const char *key) {
  for (int i = 0; known_keys[i]; i++) {
    if (strcmp(known_keys[i], "dmi.*") == 0) {
      if (strncmp(key, "dmi.", 4) == 0 && key[4] && !strchr(key + 4, '/')) return true;
    } else if (strcmp(known_keys[i], key) == 0) {
      return true;
    }
  }
  return false;
}

static void split_words(char *value, char **items, int *n, const char *file, int line) {
  for (char *tok = strtok(value, " \t"); tok; tok = strtok(NULL, " \t")) {
    if (*n == MAX_ITEMS) die("%s:%d: too many entries", file, line);
    items[(*n)++] = xstrdup(tok);
  }
}

static void parse_rules_file(const char *path) {
  FILE *f = fopen(path, "re");
  if (!f) die("cannot read %s: %s", path, strerror(errno));

  char buf[1024];
  int lineno = 0;
  rule *cur = NULL;
  while (fgets(buf, sizeof buf, f)) {
    lineno++;
    char *s = trim(buf);
    if (!*s || *s == '#' || *s == ';') continue;

    if (*s == '[') {
      char *end = strchr(s, ']');
      if (!end || end[1]) die("%s:%d: bad section header", path, lineno);
      *end = '\0';
      rules = xrealloc(rules, (nrules + 1) * sizeof(rule));
      cur = &rules[nrules++];
      memset(cur, 0, sizeof *cur);
      cur->name = xstrdup(trim(s + 1));
      cur->file = xstrdup(path);
      cur->line = lineno;
      continue;
    }

    char *eq = strchr(s, '=');
    if (!eq) die("%s:%d: expected key = value", path, lineno);
    if (!cur) die("%s:%d: key outside of a [rule] section", path, lineno);
    *eq = '\0';
    char *key = trim(s);
    char *value = trim(eq + 1);

    if (strcmp(key, "packages") == 0) {
      split_words(value, cur->packages, &cur->npackages, path, lineno);
    } else if (strcmp(key, "services") == 0) {
      split_words(value, cur->services, &cur->nservices, path, lineno);
    } else if (strcmp(key, "description") == 0) {
      cur->description = xstrdup(value);
    } else {
      bool negate = *key == '!';
      if (negate) key = trim(key + 1);
      if (!known_key(key)) die("%s:%d: unknown key '%s'", path, lineno, key);
      if (cur->nconds == MAX_CONDS) die("%s:%d: too many conditions", path, lineno);
      cond *c = &cur->conds[cur->nconds++];
      snprintf(c->key, sizeof c->key, "%s", key);
      c->value = xstrdup(value);
      c->negate = negate;
    }
  }
  fclose(f);
  if (cur && cur->npackages == 0 && cur->nservices == 0)
    die("%s:%d: rule '%s' has no packages or services", path, cur->line, cur->name);
}

// Load *.rules from each directory. A file in an earlier directory shadows one
// with the same name in a later directory (so /etc overrides /usr/share), and a
// shadowing file that is empty or a /dev/null symlink masks it.
static void load_rules(void) {
  strvec names = {0}, paths = {0};
  for (size_t d = 0; d < opt.rule_dirs.n; d++) {
    DIR *dir = opendir(opt.rule_dirs.v[d]);
    if (!dir) continue;
    struct dirent *de;
    while ((de = readdir(dir))) {
      size_t len = strlen(de->d_name);
      if (len < 7 || strcmp(de->d_name + len - 6, ".rules") != 0) continue;
      if (sv_has(&names, de->d_name)) continue;
      char path[PATH_MAX];
      snprintf(path, sizeof path, "%s/%s", opt.rule_dirs.v[d], de->d_name);
      sv_push(&names, de->d_name);
      sv_push(&paths, path);
    }
    closedir(dir);
  }

  // Parse in file-name order so rule order is stable whatever the directory.
  size_t *order = xrealloc(NULL, (names.n + 1) * sizeof(size_t));
  for (size_t i = 0; i < names.n; i++) order[i] = i;
  for (size_t i = 1; i < names.n; i++)
    for (size_t j = i; j > 0 && strcmp(names.v[order[j - 1]], names.v[order[j]]) > 0; j--) {
      size_t t = order[j];
      order[j] = order[j - 1];
      order[j - 1] = t;
    }

  for (size_t i = 0; i < names.n; i++) {
    const char *path = paths.v[order[i]];
    struct stat st;
    if (stat(path, &st) != 0 || !S_ISREG(st.st_mode) || st.st_size == 0) continue;
    parse_rules_file(path);
  }
  free(order);

  // rule = NAME may only refer to a rule evaluated before it.
  for (size_t i = 0; i < nrules; i++)
    for (int j = 0; j < rules[i].nconds; j++) {
      const cond *c = &rules[i].conds[j];
      if (strcmp(c->key, "rule") != 0) continue;
      bool found = false;
      for (size_t k = 0; k < i && !found; k++) found = strcmp(rules[k].name, c->value) == 0;
      if (!found)
        die("%s:%d: rule '%s' refers to '%s', which is not defined before it", rules[i].file,
            rules[i].line, rules[i].name, c->value);
    }
}

// ----------------------------------------------------------------- hardware

typedef struct {
  strvec aliases;
  bool loaded;
} devset;

static devset system_devices;  // every device on every bus
static devset event_devices;   // --udev: just the device from the event

static void scan_system_devices(void) {
  if (system_devices.loaded) return;
  system_devices.loaded = true;

  char pattern[PATH_MAX];
  snprintf(pattern, sizeof pattern, "%s/bus/*/devices/*/modalias", opt.sysfs);
  glob_t g;
  if (glob(pattern, GLOB_NOSORT, NULL, &g) == 0) {
    char buf[4096];
    for (size_t i = 0; i < g.gl_pathc; i++)
      if (read_small(g.gl_pathv[i], buf, sizeof buf) > 0) sv_push(&system_devices.aliases, buf);
  }
  globfree(&g);

  // Neither of these sits on a bus but both have a modalias worth matching.
  const char *extra[] = {"/sys/class/dmi/id/modalias", "/sys/devices/system/cpu/modalias"};
  for (size_t i = 0; i < sizeof extra / sizeof *extra; i++) {
    char path[PATH_MAX], buf[4096];
    sys_path(path, sizeof path, extra[i]);
    if (read_small(path, buf, sizeof buf) > 0) sv_push(&system_devices.aliases, buf);
  }
}

typedef struct {
  unsigned vendor, device, class;  // class is 0xCCSSPP
} pci_id;

static bool parse_pci_alias(const char *alias, pci_id *id) {
  unsigned sv, sd, bc, sc, pi;
  if (sscanf(alias, "pci:v%8Xd%8Xsv%8Xsd%8Xbc%2Xsc%2Xi%2X", &id->vendor, &id->device, &sv, &sd,
             &bc, &sc, &pi) != 7)
    return false;
  id->class = bc << 16 | sc << 8 | pi;
  return true;
}

// "vvvv:dddd", "vvvv:*", "vvvv:dddd-dddd", each optionally "/cc", "/ccss" or
// "/ccsspp" to require a class prefix.
static bool pci_spec_matches(const char *spec, const pci_id *id) {
  char buf[64];
  snprintf(buf, sizeof buf, "%s", spec);

  char *slash = strchr(buf, '/');
  if (slash) {
    *slash = '\0';
    const char *cls = slash + 1;
    size_t len = strlen(cls);
    if (len == 0 || len > 6 || len % 2) return false;
    unsigned want = (unsigned)strtoul(cls, NULL, 16);
    unsigned shift = (unsigned)(6 - len) * 4;
    if ((id->class >> shift) != want) return false;
  }

  char *colon = strchr(buf, ':');
  if (!colon) return false;
  *colon = '\0';
  if (strtoul(buf, NULL, 16) != id->vendor) return false;

  const char *dev = colon + 1;
  if (strcmp(dev, "*") == 0) return true;
  const char *dash = strchr(dev, '-');
  unsigned lo = (unsigned)strtoul(dev, NULL, 16);
  unsigned hi = dash ? (unsigned)strtoul(dash + 1, NULL, 16) : lo;
  return id->device >= lo && id->device <= hi;
}

// Values are '|'-separated alternatives; true if any alternative passes test.
typedef bool (*alt_test)(const char *alt, void *ctx);

static bool any_alternative(const char *value, alt_test test, void *ctx) {
  char *copy = xstrdup(value);
  bool hit = false;
  char *save = NULL;
  for (char *alt = strtok_r(copy, "|", &save); alt && !hit; alt = strtok_r(NULL, "|", &save)) {
    alt = trim(alt);
    if (*alt) hit = test(alt, ctx);
  }
  free(copy);
  return hit;
}

static bool test_modalias(const char *pattern, void *ctx) {
  devset *ds = ctx;
  for (size_t i = 0; i < ds->aliases.n; i++)
    if (fnmatch(pattern, ds->aliases.v[i], FNM_CASEFOLD) == 0) return true;
  return false;
}

static bool test_pci(const char *spec, void *ctx) {
  devset *ds = ctx;
  for (size_t i = 0; i < ds->aliases.n; i++) {
    pci_id id;
    if (parse_pci_alias(ds->aliases.v[i], &id) && pci_spec_matches(spec, &id)) return true;
  }
  return false;
}

static bool test_glob_string(const char *pattern, void *ctx) {
  return fnmatch(pattern, (const char *)ctx, FNM_CASEFOLD) == 0;
}

// "42", "42-", "42-63": decimal, inclusive.
static bool test_range(const char *spec, void *ctx) {
  long have = *(long *)ctx;
  if (have < 0) return false;
  char *end;
  long lo = strtol(spec, &end, 10);
  if (end == spec) return false;
  if (*end == '\0') return have == lo;
  if (*end != '-') return false;
  const char *hi_s = end + 1;
  long hi = *hi_s ? strtol(hi_s, NULL, 10) : LONG_MAX;
  return have >= lo && have <= hi;
}

static bool test_exists(const char *pattern, void *ctx) {
  (void)ctx;
  char path[PATH_MAX];
  sys_path(path, sizeof path, pattern);
  glob_t g;
  bool hit = glob(path, GLOB_NOSORT, NULL, &g) == 0 && g.gl_pathc > 0;
  globfree(&g);
  return hit;
}

static bool test_compatible(const char *pattern, void *ctx) {
  // ctx: NUL-separated list terminated by an empty string
  for (const char *c = ctx; *c; c += strlen(c) + 1)
    if (fnmatch(pattern, c, FNM_CASEFOLD) == 0) return true;
  return false;
}

// x86 CPU modalias: cpu:type:x86,venVVVVfamFFFFmodMMMM:feature:...
static struct {
  bool loaded;
  char vendor[16];
  long family, model;
} cpu = {.family = -1, .model = -1};

static void load_cpu(void) {
  if (cpu.loaded) return;
  cpu.loaded = true;
  char path[PATH_MAX], buf[4096];
  sys_path(path, sizeof path, "/sys/devices/system/cpu/modalias");
  if (read_small(path, buf, sizeof buf) <= 0) return;
  unsigned ven, fam, mod;
  if (sscanf(buf, "cpu:type:x86,ven%4xfam%4xmod%4x", &ven, &fam, &mod) == 3) {
    // X86_VENDOR_* from arch/x86/include/asm/processor.h
    const char *names[] = {"intel", "cyrix", "amd", "umc", "centaur", "transmeta", "nsc",
                           "hygon", "zhaoxin", "vortex"};
    if (ven < sizeof names / sizeof *names)
      snprintf(cpu.vendor, sizeof cpu.vendor, "%s", names[ven]);
    cpu.family = fam;
    cpu.model = mod;
  }
}

static int battery_cache = -1;

static bool battery_present(void) {
  if (battery_cache >= 0) return battery_cache;
  battery_cache = 0;
  char dirpath[PATH_MAX];
  sys_path(dirpath, sizeof dirpath, "/sys/class/power_supply");
  DIR *dir = opendir(dirpath);
  if (!dir) return false;
  struct dirent *de;
  while ((de = readdir(dir)) && !battery_cache) {
    if (de->d_name[0] == '.') continue;
    char path[PATH_MAX], buf[64];
    snprintf(path, sizeof path, "%s/%s/type", dirpath, de->d_name);
    if (read_small(path, buf, sizeof buf) < 0 || strcmp(buf, "Battery") != 0) continue;
    snprintf(path, sizeof path, "%s/%s/present", dirpath, de->d_name);
    if (read_small(path, buf, sizeof buf) < 0 || strcmp(buf, "1") != 0) continue;
    // Mice, headsets and other peripherals report scope=Device.
    snprintf(path, sizeof path, "%s/%s/scope", dirpath, de->d_name);
    if (read_small(path, buf, sizeof buf) >= 0 && strcmp(buf, "Device") == 0) continue;
    battery_cache = 1;
  }
  closedir(dir);
  return battery_cache;
}

static bool package_installed(const char *name);

static bool test_installed(const char *name, void *ctx) {
  (void)ctx;
  return package_installed(name);
}

static bool eval_cond(const cond *c, const rule *self) {
  bool hit = false;
  const char *k = c->key;

  if (is_device_key(k)) {
    // In udev mode, positive device conditions look at the event's device only
    // (so a rule fires when its device appears); negative ones still ask about
    // the whole machine.
    devset *ds = &system_devices;
    if (opt.udev && !c->negate) {
      ds = &event_devices;
    } else {
      scan_system_devices();
    }
    hit = any_alternative(c->value, strcmp(k, "pci") == 0 ? test_pci : test_modalias, ds);
  } else if (strncmp(k, "dmi.", 4) == 0) {
    char rel[PATH_MAX], path[PATH_MAX], buf[256] = "";
    snprintf(rel, sizeof rel, "/sys/class/dmi/id/%s", k + 4);
    sys_path(path, sizeof path, rel);
    if (read_small(path, buf, sizeof buf) >= 0) hit = any_alternative(c->value, test_glob_string, buf);
  } else if (strcmp(k, "cpu.vendor") == 0) {
    load_cpu();
    hit = cpu.vendor[0] && any_alternative(c->value, test_glob_string, cpu.vendor);
  } else if (strcmp(k, "cpu.family") == 0) {
    load_cpu();
    hit = any_alternative(c->value, test_range, &cpu.family);
  } else if (strcmp(k, "cpu.model") == 0) {
    load_cpu();
    hit = any_alternative(c->value, test_range, &cpu.model);
  } else if (strcmp(k, "arch") == 0) {
    struct utsname u;
    uname(&u);
    hit = any_alternative(c->value, test_glob_string, u.machine);
  } else if (strcmp(k, "battery") == 0) {
    bool want = strcmp(c->value, "yes") == 0 || strcmp(c->value, "true") == 0;
    hit = battery_present() == want;
  } else if (strcmp(k, "exists") == 0) {
    hit = any_alternative(c->value, test_exists, NULL);
  } else if (strcmp(k, "rule") == 0) {
    for (const rule *r = rules; r < self; r++)
      if (strcmp(r->name, c->value) == 0) hit = r->matched;
  } else if (strcmp(k, "installed") == 0) {
    hit = any_alternative(c->value, test_installed, NULL);
  } else if (strcmp(k, "compatible") == 0) {
    char path[PATH_MAX], buf[4096];
    sys_path(path, sizeof path, "/sys/firmware/devicetree/base/compatible");
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    if (fd >= 0) {
      ssize_t n = read(fd, buf, sizeof buf - 2);
      close(fd);
      if (n > 0) {
        buf[n] = buf[n + 1] = '\0';
        hit = any_alternative(c->value, test_compatible, buf);
      }
    }
  }
  return c->negate ? !hit : hit;
}

static bool rule_has_positive_device_cond(const rule *r) {
  for (int i = 0; i < r->nconds; i++)
    if (is_device_key(r->conds[i].key) && !r->conds[i].negate) return true;
  return false;
}

static bool eval_rule(rule *r) {
  // In udev mode only rules tied to a device can fire for that device.
  if (opt.udev && !rule_has_positive_device_cond(r)) {
    r->failed = "(not a device rule)";
    return false;
  }
  // Device conditions first: they are the cheapest way to rule a rule out.
  for (int pass = 0; pass < 2; pass++)
    for (int i = 0; i < r->nconds; i++) {
      const cond *c = &r->conds[i];
      if (is_device_key(c->key) != (pass == 0)) continue;
      if (!eval_cond(c, r)) {
        r->failed = c->key;
        return false;
      }
    }
  return true;
}

// ----------------------------------------------------------- installed state

static strvec installed;  // sorted package names
static strvec provided;   // names provided by installed packages (lazy)
static bool installed_loaded, provides_loaded;

static void load_installed(void) {
  if (installed_loaded) return;
  installed_loaded = true;
  char dirpath[PATH_MAX];
  root_path(dirpath, sizeof dirpath, "/var/lib/pacman/local");
  DIR *dir = opendir(dirpath);
  if (!dir) return;
  struct dirent *de;
  while ((de = readdir(dir))) {
    if (de->d_name[0] == '.' || strcmp(de->d_name, "ALPM_DB_VERSION") == 0) continue;
    // name-pkgver-pkgrel: strip the last two dash-separated fields
    char name[256];
    snprintf(name, sizeof name, "%s", de->d_name);
    for (int i = 0; i < 2; i++) {
      char *dash = strrchr(name, '-');
      if (dash) *dash = '\0';
    }
    sv_push(&installed, name);
  }
  closedir(dir);
  if (installed.n) qsort(installed.v, installed.n, sizeof(char *), cmpstr);
}

static void load_provides(void) {
  if (provides_loaded) return;
  provides_loaded = true;
  char dirpath[PATH_MAX];
  root_path(dirpath, sizeof dirpath, "/var/lib/pacman/local");
  DIR *dir = opendir(dirpath);
  if (!dir) return;
  struct dirent *de;
  while ((de = readdir(dir))) {
    if (de->d_name[0] == '.') continue;
    char path[PATH_MAX];
    snprintf(path, sizeof path, "%s/%s/desc", dirpath, de->d_name);
    FILE *f = fopen(path, "re");
    if (!f) continue;
    char line[512];
    bool in = false;
    while (fgets(line, sizeof line, f)) {
      char *s = trim(line);
      if (*s == '%') {
        if (in) break;
        in = strcmp(s, "%PROVIDES%") == 0;
      } else if (in && *s) {
        s[strcspn(s, "<>=")] = '\0';
        sv_push(&provided, s);
      }
    }
    fclose(f);
  }
  closedir(dir);
}

static bool package_installed(const char *name) {
  load_installed();
  if (installed.n && bsearch(&name, installed.v, installed.n, sizeof(char *), cmpstr)) return true;
  load_provides();
  return sv_has(&provided, name);
}

static bool service_enabled(const char *unit) {
  char rel[PATH_MAX], pattern[PATH_MAX];
  snprintf(rel, sizeof rel, "/etc/systemd/system/*.*/%s", unit);
  root_path(pattern, sizeof pattern, rel);
  glob_t g;
  bool hit = glob(pattern, GLOB_NOSORT, NULL, &g) == 0 && g.gl_pathc > 0;
  globfree(&g);
  return hit;
}

// ----------------------------------------------------------------- actions

static int run(char *const argv[]) {
  if (opt.verbose) {
    fputs("+", stderr);
    for (int i = 0; argv[i]; i++) fprintf(stderr, " %s", argv[i]);
    fputc('\n', stderr);
  }
  pid_t pid;
  int err = posix_spawnp(&pid, argv[0], NULL, NULL, argv, environ);
  if (err) {
    fprintf(stderr, "omarchy-hwdetect: cannot run %s: %s\n", argv[0], strerror(err));
    return -1;
  }
  int status;
  while (waitpid(pid, &status, 0) < 0)
    if (errno != EINTR) return -1;
  return WIFEXITED(status) ? WEXITSTATUS(status) : -1;
}

// Start services only on a booted system, never inside a chroot or image.
static bool live_system(void) {
  if (root_prefix[0]) return false;
  if (access("/run/systemd/system", F_OK) != 0) return false;
  struct stat self, init;
  if (stat("/", &self) != 0 || stat("/proc/1/root", &init) != 0) return false;
  return self.st_dev == init.st_dev && self.st_ino == init.st_ino;
}

static int build_argv(char **argv, int max, bool sudo, const char *const *head, strvec *tail) {
  int n = 0;
  if (sudo) argv[n++] = "sudo";
  for (int i = 0; head[i]; i++) argv[n++] = (char *)head[i];
  for (size_t i = 0; i < tail->n && n < max - 1; i++) argv[n++] = tail->v[i];
  argv[n] = NULL;
  return n;
}

static int install_packages(strvec *pkgs) {
  bool sudo = geteuid() != 0;
  const char *head_root[] = {"pacman", "--sysroot", opt.root, "-S", "--noconfirm", "--needed", "--", NULL};
  const char *head[] = {"pacman", "-S", "--noconfirm", "--needed", "--", NULL};
  char **argv = xrealloc(NULL, (pkgs->n + 16) * sizeof(char *));
  build_argv(argv, (int)pkgs->n + 16, sudo, root_prefix[0] ? head_root : head, pkgs);
  int rc = run(argv);
  free(argv);
  return rc;
}

static int enable_services(strvec *units) {
  bool sudo = geteuid() != 0;
  char root_arg[PATH_MAX + 8];
  snprintf(root_arg, sizeof root_arg, "--root=%s", opt.root);
  const char *head_root[] = {"systemctl", root_arg, "enable", "--", NULL};
  const char *head_live[] = {"systemctl", "enable", "--now", "--no-block", "--", NULL};
  const char *head[] = {"systemctl", "enable", "--", NULL};
  const char *const *h = root_prefix[0] ? head_root : live_system() ? head_live : head;
  char **argv = xrealloc(NULL, (units->n + 16) * sizeof(char *));
  build_argv(argv, (int)units->n + 16, sudo, h, units);
  int rc = run(argv);
  free(argv);
  return rc;
}

// --------------------------------------------------------------------- main

static void usage(FILE *out) {
  fputs(
      "Usage: omarchy-hwdetect [OPTIONS]\n"
      "\n"
      "Detect hardware and install the packages and enable the services it needs.\n"
      "\n"
      "  -n, --dry-run        Show what would be installed and enabled; change nothing\n"
      "  -v, --verbose        Explain why each rule did or did not match\n"
      "      --udev           udev IMPORT{program} mode: match $MODALIAS only and print\n"
      "                       OMARCHY_HWDETECT_PENDING=1 when something is missing\n"
      "      --root DIR       Operate on the system mounted at DIR (pacman --sysroot,\n"
      "                       systemctl --root); rules are read from DIR too\n"
      "      --rules DIR      Read rules from DIR (repeatable; replaces the defaults)\n"
      "      --sysfs DIR      Read hardware from DIR instead of /sys (testing)\n"
      "      --list-packages  Print every package any rule can install (ISO mirror)\n"
      "  -h, --help           Show this help\n"
      "      --version        Show version\n",
      out);
}

int main(int argc, char **argv) {
  enum { OPT_UDEV = 256, OPT_ROOT, OPT_RULES, OPT_SYSFS, OPT_LIST, OPT_VERSION };
  static const struct option longopts[] = {
      {"dry-run", no_argument, NULL, 'n'},
      {"verbose", no_argument, NULL, 'v'},
      {"udev", no_argument, NULL, OPT_UDEV},
      {"root", required_argument, NULL, OPT_ROOT},
      {"rules", required_argument, NULL, OPT_RULES},
      {"sysfs", required_argument, NULL, OPT_SYSFS},
      {"list-packages", no_argument, NULL, OPT_LIST},
      {"help", no_argument, NULL, 'h'},
      {"version", no_argument, NULL, OPT_VERSION},
      {0}};

  int ch;
  while ((ch = getopt_long(argc, argv, "nvh", longopts, NULL)) != -1) {
    switch (ch) {
      case 'n': opt.dry_run = true; break;
      case 'v': opt.verbose = true; break;
      case OPT_UDEV: opt.udev = true; break;
      case OPT_ROOT: opt.root = optarg; break;
      case OPT_RULES: sv_push(&opt.rule_dirs, optarg); break;
      case OPT_SYSFS: opt.sysfs = optarg; break;
      case OPT_LIST: opt.list_packages = true; break;
      case 'h': usage(stdout); return 0;
      case OPT_VERSION: puts("omarchy-hwdetect " VERSION); return 0;
      default: usage(stderr); return 2;
    }
  }
  if (optind < argc) {
    usage(stderr);
    return 2;
  }

  if (opt.root[0] != '/') die("--root must be an absolute path");
  if (strcmp(opt.root, "/") != 0) {
    snprintf(root_prefix, sizeof root_prefix, "%s", opt.root);
    size_t len = strlen(root_prefix);
    while (len > 1 && root_prefix[len - 1] == '/') root_prefix[--len] = '\0';
  }

  if (opt.rule_dirs.n == 0) {
    const char *defaults[] = {"/etc/omarchy/hwdetect/rules.d", "/usr/share/omarchy/hwdetect/rules.d"};
    for (size_t i = 0; i < 2; i++) {
      char path[PATH_MAX];
      root_path(path, sizeof path, defaults[i]);
      sv_push(&opt.rule_dirs, path);
    }
  }
  load_rules();

  if (opt.list_packages) {
    strvec all = {0};
    for (size_t i = 0; i < nrules; i++)
      for (int j = 0; j < rules[i].npackages; j++) sv_push_unique(&all, rules[i].packages[j]);
    if (all.n) qsort(all.v, all.n, sizeof(char *), cmpstr);
    for (size_t i = 0; i < all.n; i++) puts(all.v[i]);
    return 0;
  }

  if (opt.udev) {
    const char *alias = getenv("MODALIAS");
    if (!alias || !*alias) return 0;
    sv_push(&event_devices.aliases, alias);
    event_devices.loaded = true;
  }

  strvec pkgs = {0}, units = {0};
  for (size_t i = 0; i < nrules; i++) {
    rule *r = &rules[i];
    r->matched = eval_rule(r);
    if (!r->matched) {
      if (opt.verbose && !opt.udev) fprintf(stderr, "skip  %-28s %s did not match\n", r->name, r->failed);
      continue;
    }
    if (!opt.udev) {
      if (r->description)
        printf("match %-28s %s\n", r->name, r->description);
      else
        printf("match %s\n", r->name);
    }
    for (int j = 0; j < r->npackages; j++)
      if (!package_installed(r->packages[j])) sv_push_unique(&pkgs, r->packages[j]);
    for (int j = 0; j < r->nservices; j++)
      if (!service_enabled(r->services[j])) sv_push_unique(&units, r->services[j]);
  }

  if (opt.udev) {
    // Never install from udev: workers are short-lived and killed after a
    // timeout. Hand off to omarchy-hwdetect.service through SYSTEMD_WANTS.
    if (pkgs.n || units.n) puts("OMARCHY_HWDETECT_PENDING=1");
    return 0;
  }

  if (pkgs.n == 0 && units.n == 0) {
    puts("nothing to do");
    return 0;
  }

  const char *verb = opt.dry_run ? "would " : "";
  if (pkgs.n) {
    printf("%sinstall:", verb);
    for (size_t i = 0; i < pkgs.n; i++) printf(" %s", pkgs.v[i]);
    putchar('\n');
  }
  if (units.n) {
    printf("%senable:", verb);
    for (size_t i = 0; i < units.n; i++) printf(" %s", units.v[i]);
    putchar('\n');
  }
  if (opt.dry_run) return 0;
  fflush(stdout);

  if (pkgs.n && install_packages(&pkgs) != 0) die("pacman failed");

  // A unit is enabled only once its package put the unit file in place.
  if (units.n && enable_services(&units) != 0) die("systemctl enable failed");
  return 0;
}

// Minimal independent C peer for the CLAP ABI tests. One live instance at a time.
// A copy whose path contains "Hostile" is a different plugin, which crashes or freezes on
// command (see the end of this file).
#include <stdint.h>
#include <stdbool.h>
#include <stdio.h>
#include <signal.h>
#include <string.h>
#include <unistd.h>
#include <fcntl.h>
#include <math.h>
#include <pthread.h>
#include <stdlib.h>
#include <sys/mman.h>

typedef struct Host Host;
typedef struct Plugin Plugin;
typedef struct Factory Factory;
typedef struct {
    uint32_t version[3];
    const char *id, *name, *vendor, *url, *manual, *support, *release, *description;
    const char **features;
} Descriptor;
struct Host {
    uint32_t version[3];
    void *data;
    const char *name, *vendor, *url, *release;
    const void *(*extension)(const Host *, const char *);
    void (*restart)(const Host *), (*process)(const Host *), (*callback)(const Host *);
};
typedef struct {
    uint32_t size, time;
    uint16_t space, type;
    uint32_t flags;
} Header;
typedef struct { Header h; int32_t id; int16_t port, channel, key; double velocity; } Note;
typedef struct { Header h; uint16_t port; uint8_t data[3]; } Midi;
typedef struct Input Input;
typedef struct Output Output;
struct Input {
    void *ctx;
    uint32_t (*size)(const Input *);
    const Header *(*get)(const Input *, uint32_t);
};
struct Output {
    void *ctx;
    bool (*push)(const Output *, const Header *);
};
typedef struct {
    float **data;
    double **data64;
    uint32_t channels, latency;
    uint64_t mask;
} Buffer;
typedef struct {
    int64_t time;
    uint32_t frames;
    const void *transport;
    const Buffer *in;
    Buffer *out;
    uint32_t inputs, outputs;
    const Input *events;
    const Output *changes;
} Process;
struct Plugin {
    const Descriptor *desc;
    void *data;
    bool (*init)(const Plugin *);
    void (*destroy)(const Plugin *);
    bool (*activate)(const Plugin *, double, uint32_t, uint32_t);
    void (*deactivate)(const Plugin *);
    bool (*start)(const Plugin *);
    void (*stop)(const Plugin *), (*reset)(const Plugin *);
    int32_t (*process)(const Plugin *, const Process *);
    const void *(*extension)(const Plugin *, const char *);
    void (*main_thread)(const Plugin *);
};
struct Factory {
    uint32_t (*count)(const Factory *);
    const Descriptor *(*get)(const Factory *, uint32_t);
    const Plugin *(*create)(const Factory *, const Host *, const char *);
};
static const Descriptor descriptors[] = {
    {{1,2,0}, "org.example.mono", "Mono"},
    {{1,2,0}, "org.example.gain", "Gain"}
};
static char log_path[4096], order[64];
static const Host *host;
static unsigned gain, activations, limit;
static int64_t time_seen;
static bool pending, active, mono, called, ticked, readable, flushed;
static int pipefd[2];
static const struct Threads {
    bool (*main)(const Host *), (*audio)(const Host *);
} *threads;
static const struct Timers {
    bool (*add)(const Host *, uint32_t, uint32_t *), (*remove)(const Host *, uint32_t);
} *timers;
static const struct Fds {
    bool (*add)(const Host *, int, uint32_t), (*modify)(const Host *, int, uint32_t), (*remove)(const Host *, int);
} *fds;

static void record(char c) {
    size_t i = strlen(order);
    if (i + 1 < sizeof(order)) { order[i] = c; order[i+1] = 0; }
}
static bool init(const Plugin *p) {
    order[0] = 0;
    record('I');
    activations = time_seen = 0;
    gain = 1;
    called = ticked = readable = flushed = false;
    threads = host->extension(host,"clap.thread-check");
    timers = host->extension(host,"clap.timer-support");
    fds = host->extension(host,"clap.posix-fd-support");
    if (!threads || !threads->main(host) || threads->audio(host)
        || !host->extension(host,"clap.log") || !host->extension(host,"clap.state")
        || !host->extension(host,"clap.gui") || !host->extension(host,"clap.latency")
        || !host->extension(host,"clap.params") || !timers || !fds) return false;
    host->callback(host);
    uint32_t timer;
    return timers->add(host, 5, &timer) && !pipe(pipefd) && fds->add(host,pipefd[0],0)
        && fds->modify(host,pipefd[0],1) && write(pipefd[1],"x",1) == 1;
}
static void notify_latency(void) {
    const struct { void (*changed)(const Host *); } *lat = host->extension(host,"clap.latency");
    if (called && ticked && readable) lat->changed(host);
}
static void main_thread(const Plugin *p) { called = threads->main(host); notify_latency(); }
static void on_timer(const Plugin *p, uint32_t id) { ticked = threads->main(host) && timers->remove(host,id); notify_latency(); }
static void on_fd(const Plugin *p, int fd, uint32_t flags) {
    readable = threads->main(host) && fd == pipefd[0] && (flags & 1) && fds->remove(host,fd);
    notify_latency();
}
static bool activate(const Plugin *p, double rate, uint32_t min, uint32_t max) {
    record('A');
    limit = max;
    activations++;
    // The test can hold a restart open while the audio thread delivers MIDI.
    if (!mono && activations == 2 && !access(log_path,F_OK)) {
        FILE *f = fopen(log_path, "w");
        if (f) { fputs("busy", f); fclose(f); }
        for (int i = 0; i < 5000 && !access(log_path,F_OK); i++) usleep(1000);
    }
    active = threads->main(host) && rate == 48000 && min == 1 && max == 4;
    return active;
}
static bool start(const Plugin *p) { record('S'); return threads->audio(host); }
static void stop(const Plugin *p) { record(threads->audio(host) ? 'T' : '!'); }
static void deactivate(const Plugin *p) { active = false; record(threads->main(host) ? 'D' : '!'); }
static void destroy(const Plugin *p) {
    record(threads && threads->main(host) ? 'X' : '!');
    close(pipefd[0]);
    close(pipefd[1]);
    FILE *f = fopen(log_path, "a");
    if (f) { fprintf(f, "%s\n",order); fclose(f); }
}
static uint32_t latency(const Plugin *p) {
    if (!active) record('!');
    return threads->main(host) && called && ticked && readable ? 36 + activations : 0;
}
static uint32_t port_count(const Plugin *p, bool input) { return input ? 2 : 1; }
typedef struct {
    uint32_t id;
    char name[256];
    uint32_t flags, channels;
    const char *type;
    uint32_t pair;
} Port;
static bool port(const Plugin *p, uint32_t i, bool input, Port *out) {
    out->channels = mono ? (i == 0) : 2;
    return true;
}
typedef struct Writer Writer;
typedef struct Reader Reader;
struct Writer { void *ctx; int64_t (*write)(const Writer *, const void *, uint64_t); };
struct Reader { void *ctx; int64_t (*read)(const Reader *, void *, uint64_t); };
static bool save(const Plugin *p, const Writer *s) {
    uint8_t v = gain, marker = 0xab;
    return threads->main(host) && s->write(s,&v,1) == 1 && s->write(s,&marker,1) == 1;
}
static bool load(const Plugin *p, const Reader *s) {
    uint8_t bytes[8];
    if (!activations || !threads->main(host) || s->read(s,bytes,8) != 2 || bytes[1] != 0xab
        || s->read(s,bytes,1) != 0) return false;
    gain = bytes[0];
    return true;
}
static uint32_t param_count(const Plugin *p) { return 1; }
typedef struct {
    uint32_t id, flags;
    void *cookie;
    char name[256], module[1024];
    double min, max, initial;
} Param;
static bool param_info(const Plugin *p, uint32_t index, Param *out) {
    if (index) return false;
    *out = (Param){.name = "Gain", .max = 255, .initial = 1};
    return true;
}
static bool value(const Plugin *p, uint32_t id, double *out) { *out = gain; return id == 0; }
static void flush(const Plugin *p, const Input *in, const Output *out) {
    Header gesture = {sizeof(Header)+4,0,0,7,0};
    flushed = threads->audio(host) && in->size(in) == 0 && out->push(out,&gesture);
    if (flushed) { gain = 5; pending = false; }
}
static int32_t process(const Plugin *p, const Process *b) {
    if (!threads->audio(host) || b->transport || b->inputs != 2 || b->outputs != 1
        || b->frames > limit || b->time != time_seen) return 0;
    time_seen += b->frames;
    if (pending) {
        Header gesture = {sizeof(Header)+4,0,0,7,0};
        if (b->changes->push(b->changes,&gesture)) gain = 4;
        pending = false;
    }
    const Input *ev = b->events;
    uint32_t n = ev->size(ev);
    if (ev->get(ev,n)) return 0;
    if (n == 4) {
        const Note *on = (const Note *)ev->get(ev,0), *off = (const Note *)ev->get(ev,1);
        const Note *zero = (const Note *)ev->get(ev,2);
        const Midi *cc = (const Midi *)ev->get(ev,3);
        if (on->h.size != 40 || on->h.type || on->id != -1 || on->channel != 3 || on->key != 60
            || on->velocity != 1 || off->h.type != 1 || off->velocity != 42.0 / 127
            || zero->h.type != 1 || zero->velocity || cc->h.size != 24 || cc->h.type != 10
            || cc->h.time || cc->h.space || cc->data[0] != 0xb3 || cc->data[1] != 7 || cc->data[2] != 99)
            return 0;
        record('M');
    } else if (n == 1) {
        const Midi *cc = (const Midi *)ev->get(ev,0);
        switch (cc->data[1]) {
          case 1: host->restart(host); break;
          case 2: return 0;
          case 3: {
              const struct { void *rescan, *clear; void (*request)(const Host *); } *params =
                  host->extension(host,"clap.params");
              pending = true;
              params->request(host);
              break;
          }
        }
    } else if (n) return 0;
    for (unsigned c=0; c<b->out->channels; c++)
        for (unsigned i=0; i<b->frames; i++)
            b->out->data[c][i] = gain*b->in->data[c][i] + (mono ? 0 : b->in[1].data[c][i]);
    return 1;
}
static const void *extension(const Plugin *p, const char *id) {
    static const void *ports[] = {port_count,port}, *state[] = {save,load}, *delay[] = {latency};
    static const void *params[] = {param_count,param_info,value,NULL,NULL,flush};
    static const void *timer[] = {on_timer}, *fd[] = {on_fd};
    if (!strcmp(id,"clap.audio-ports")) return ports;
    if (!strcmp(id,"clap.state")) return state;
    if (!strcmp(id,"clap.latency")) return delay;
    if (!strcmp(id,"clap.params")) return params;
    if (!strcmp(id,"clap.timer-support")) return timer;
    if (!strcmp(id,"clap.posix-fd-support")) return fd;
    return NULL;
}
static uint32_t count(const Factory *f) { return 3; }
static const Descriptor *get(const Factory *f, uint32_t i) { return i == 1 ? NULL : &descriptors[i/2]; }
static const Plugin *create(const Factory *f, const Host *h, const char *id) {
    if (h->version[0] != 1 || h->version[1] != 2 || h->version[2] || strcmp(h->name,"Bubbleton")
        || strcmp(h->vendor,"Bubbleton") || strcmp(h->url,HOST_URL) || strcmp(h->release,HOST_VERSION)) return NULL;
    host = h;
    mono = !strcmp(id,descriptors[0].id);
    static Plugin plugin = {NULL,NULL,init,destroy,activate,deactivate,start,stop,NULL,process,extension,main_thread};
    plugin.desc = &descriptors[!mono];
    return &plugin;
}

// The hostile plugin. `<path>.cmd` is a file of three little-endian uint32: the place, the
// fault, and a count of faults that fired. An outside program maps it and writes the fault
// first, then the place, so a fault starts at an exact block. A copy named "HostileSynth" is
// an instrument (no input, a steady tone). The effect halves its input, 64 samples late.
enum { P_NONE, P_PROCESS, P_MAIN, P_EDITOR, P_LOAD, P_THREAD, P_STATE, P_ACTIVATE, P_RESET };
enum { F_NONE, F_SEGV, F_ABORT, F_EXIT, F_HEAP, F_LOOP, F_SLOW, F_BLOCK };
enum { DELAY = 64 };
static volatile uint32_t *hostile;
static bool hostile_synth, shown;
static double hostile_rate, phase;
static float line[2][DELAY];
static unsigned line_at;
static uint8_t hostile_gain = 128;

static void fault(uint32_t place) {
    if (!hostile || hostile[0] != place) return;
    uint32_t what = hostile[1];
    // One shot, so a reloaded plugin works again. A fault of 0x100 and above stays armed.
    if (what < 0x100) hostile[0] = P_NONE;
    hostile[2]++;
    __sync_synchronize();
    switch (what & 0xff) {
      case F_SEGV: *(volatile int *)8 = 1; break;
      case F_ABORT: abort();
      case F_EXIT: exit(3);
      case F_HEAP: {
          // Overrun a small block far into its neighbours, then keep using the heap.
          char *block = malloc(24);
          for (volatile char *c = block; c < block + 16384; c++) *c = 0x5a;
          for (int i = 0; i < 4096; i++) free(malloc(16 + i));
          free(block);
          break;
      }
      case F_LOOP: for (volatile unsigned i = 0;; i++) {}
      case F_SLOW: usleep(20000); break;
      case F_BLOCK: for (;;) pause();
    }
}
static void *own_thread(void *arg) {
    for (;;) { usleep(2000); fault(P_THREAD); }
}
static bool h_init(const Plugin *p) {
    fault(P_LOAD);
    timers = host->extension(host,"clap.timer-support");
    uint32_t id;
    pthread_t t;
    return timers && timers->add(host,20,&id) && !pthread_create(&t,NULL,own_thread,NULL);
}
static void h_destroy(const Plugin *p) {}
static void h_timer(const Plugin *p, uint32_t id) { fault(P_MAIN); }
static bool h_activate(const Plugin *p, double rate, uint32_t min, uint32_t max) {
    fault(P_ACTIVATE);
    hostile_rate = rate;
    memset(line,0,sizeof(line));
    return true;
}
static void h_deactivate(const Plugin *p) {}
static bool h_start(const Plugin *p) { return true; }
static void h_stop(const Plugin *p) {}
static uint32_t h_latency(const Plugin *p) { return hostile_synth ? 0 : DELAY; }
static uint32_t h_ports(const Plugin *p, bool input) { return !(input && hostile_synth); }
static bool h_port(const Plugin *p, uint32_t i, bool input, Port *out) { out->channels = 2; return true; }
static bool h_save(const Plugin *p, const Writer *s) { fault(P_STATE); return s->write(s,&hostile_gain,1) == 1; }
static bool h_load(const Plugin *p, const Reader *s) { return s->read(s,&hostile_gain,1) == 1; }
static int32_t h_process(const Plugin *p, const Process *b) {
    if (hostile && hostile[0] == P_RESET) { hostile[0] = P_NONE; phase = 0; }
    fault(P_PROCESS);
    float g = hostile_gain / 256.0f, **out = b->out->data;
    for (uint32_t i = 0; i < b->frames; i++) {
        if (hostile_synth) {
            out[0][i] = out[1][i] = g * (float)sin(phase);
            phase = fmod(phase + 6.283185307179586 * 440 / hostile_rate, 6.283185307179586);
            continue;
        }
        for (int c = 0; c < 2; c++) {
            float in = b->in->data[c][i];
            out[c][i] = g * line[c][line_at];
            line[c][line_at] = in;
        }
        line_at = (line_at + 1) % DELAY;
    }
    return 1;
}
// clap.gui, with an empty window: the host's own frame is enough to be closed or to freeze.
static bool g_api(const Plugin *p, const char *api, bool floating) { return !floating; }
static bool g_preferred(const Plugin *p, const char **api, bool *floating) { return false; }
static bool g_create(const Plugin *p, const char *api, bool floating) { return true; }
static void g_destroy(const Plugin *p) { shown = false; }
static bool g_scale(const Plugin *p, double scale) { return false; }
static bool g_size(const Plugin *p, uint32_t *w, uint32_t *h) { *w = 320; *h = 200; return true; }
static bool g_no(const Plugin *p) { return false; }
static bool g_parent(const Plugin *p, const void *window) { return true; }
static void g_title(const Plugin *p, const char *title) {}
static bool g_show(const Plugin *p) { shown = true; fault(P_EDITOR); return true; }
static bool g_hide(const Plugin *p) { shown = false; return true; }

static const void *h_extension(const Plugin *p, const char *id) {
    static const void *ports[] = {h_ports,h_port}, *state[] = {h_save,h_load}, *delay[] = {h_latency};
    static const void *timer[] = {h_timer};
    static const void *gui[] = {g_api,g_preferred,g_create,g_destroy,g_scale,g_size,g_no,g_no,g_no,g_no,
                                g_parent,g_no,g_title,g_show,g_hide};
    if (!strcmp(id,"clap.audio-ports")) return ports;
    if (!strcmp(id,"clap.state")) return state;
    if (!strcmp(id,"clap.latency")) return delay;
    if (!strcmp(id,"clap.timer-support")) return timer;
    if (!strcmp(id,"clap.gui")) return gui;
    return NULL;
}
static const char *effect_features[] = {"audio-effect",NULL}, *synth_features[] = {"instrument",NULL};
static Descriptor hostile_descriptor = {{1,2,0}, "org.example.hostile", "Hostile"};
static uint32_t h_count(const Factory *f) { return 1; }
static const Descriptor *h_get(const Factory *f, uint32_t i) { return i ? NULL : &hostile_descriptor; }
static const Plugin *h_create(const Factory *f, const Host *h, const char *id) {
    static Plugin plugin = {&hostile_descriptor,NULL,h_init,h_destroy,h_activate,h_deactivate,h_start,h_stop,
                            NULL,h_process,h_extension,NULL};
    host = h;
    return &plugin;
}
static bool enter_hostile(const char *path) {
    char cmd[4200];
    snprintf(cmd,sizeof(cmd),"%s.cmd",path);
    int fd = open(cmd,O_RDWR);
    void *map = fd < 0 ? MAP_FAILED : mmap(NULL,12,PROT_READ|PROT_WRITE,MAP_SHARED,fd,0);
    if (map != MAP_FAILED) hostile = map;
    hostile_synth = strstr(path,"HostileSynth") != NULL;
    hostile_descriptor.features = hostile_synth ? synth_features : effect_features;
    return true;
}

static bool is_hostile;
static bool enter(const char *path) {
    is_hostile = strstr(path,"Hostile") != NULL;
    if (is_hostile) return enter_hostile(path);
    if (strstr(path,"Crash.clap")) raise(SIGKILL);
    if (log_path[0] || !strstr(path,"Gain.CLAP")) return false;
    snprintf(log_path,sizeof(log_path),"%s.events",path);
    return true;
}
static const void *factory(const char *id) {
    static const Factory f = {count,get,create}, h = {h_count,h_get,h_create};
    return strcmp(id,"clap.plugin-factory") ? NULL : is_hostile ? &h : &f;
}
const struct {
    uint32_t version[3];
    bool (*init)(const char *);
    void (*deinit)(void);
    const void *(*factory)(const char *);
} clap_entry = {{1,2,0},enter,NULL,factory};

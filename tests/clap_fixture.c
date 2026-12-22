// Minimal independent C peer for the CLAP ABI tests. One live instance at a time.
#include <stdint.h>
#include <stdbool.h>
#include <stdio.h>
#include <signal.h>
#include <string.h>
#include <unistd.h>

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
static bool enter(const char *path) {
    if (strstr(path,"Crash.clap")) raise(SIGKILL);
    if (log_path[0] || !strstr(path,"Gain.CLAP")) return false;
    snprintf(log_path,sizeof(log_path),"%s.events",path);
    return true;
}
static const void *factory(const char *id) {
    static const Factory f = {count,get,create};
    return strcmp(id,"clap.plugin-factory") ? NULL : &f;
}
const struct {
    uint32_t version[3];
    bool (*init)(const char *);
    void (*deinit)(void);
    const void *(*factory)(const char *);
} clap_entry = {{1,2,0},enter,NULL,factory};

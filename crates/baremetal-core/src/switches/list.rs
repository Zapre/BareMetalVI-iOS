//! The table of every `BAREMETAL_*` switch (see the parent module for the columns).
//!
//! Keep it sorted by scope, then by name. After an edit, run `cargo xtask switches` to
//! regenerate `docs/switches.md`.

super::switches! {
    // Host
    CACHE_DIR: String = "config, else user cache", Host, Stable, Value,
        "Root folder for derived data (shader caches, images); must be outside the repository";
    CONFIG: String = "baremetal.toml", Host, Stable, Value,
        "Path of the config file to read instead of ./baremetal.toml; it must exist";
    DATA_DIR: String = "config, else user cache", Host, Stable, Value,
        "Folder for what titles save and must keep (persistent storage); must be outside the repository";
    DECOMMIT_ZERO: Enum = "auto", Host, Experimental, Value,
        "Zeroing decommitted pool pages: auto = drop them if the host can; skip = write touched pages only; write = write all";
    FACE_TURNS: String = "unset", Host, Experimental, Value,
        "1/<of>: each face's network runs in one of every <of> frames (up to 16) and the face keeps its last shape between";
    FIDELITYFX_DIR: String = "unset", Host, Deprecated, Value,
        "Folder of the user's FidelityFX for PC, used instead of the title's console upscaler (Windows host only)";
    FOOTPRINT: Int = "5 on iOS, else off", Host, Diagnostic, Value,
        "Logs the memory footprint and (iOS) what is left before the limit every N seconds and at boot milestones; 0 = off";
    GAME_DIR: String = "unset", Host, Stable, Value,
        "Folder of the user's dump of the title";
    HEAP_OWNERS_KIB: List = "1024", Host, Diagnostic, Value,
        "Host heap blocks from this many KiB are followed by who asked for them; <KiB>,<minutes> also counts all blocks by kind";
    LAZY_BLOCKS: Bool = "on", Host, KillSwitch, UnlessZero,
        "Guest stacks and the title's audio heap are mappings paid for as written; 0 = zero-filled host heap blocks";
    LOAD_STEPS: String = "off", Host, Experimental, Value,
        "Long frames walk the title's object loader more than once: ms a frame it may take (on = 25); off = one walk a frame";
    LOG: String = "default level", Host, Stable, Value,
        "Tracing filter (EnvFilter syntax, e.g. baremetal_loader=trace,info); falls back to RUST_LOG";
    MAP_FAST: Bool = "off", Host, Experimental, OnlyOne,
        "1: a page mapped over another costs one kernel call instead of five, and own memory is not asked about";
    OBJECTS_WAITING: Int = "off", Host, Diagnostic, Value,
        "Offline: lists objects the title asked for this many seconds ago (20) and has not got, with where their bytes are";
    OFFLINE_OBJECTS: Enum = "on if offline", Host, Experimental, Value,
        "Without a source for missing pack data: objects whose bytes are not here are not loaded; log = only list them; off";
    PIPELINE_WARM: Enum = "off", Host, Experimental, Value,
        "Host store of pipeline descriptions made again at boot by a maker the GPU sets (none does; see RENDER_WARM); record";
    PIPELINE_WARM_THREADS: Int = "2", Host, Experimental, Value,
        "Background threads that make stored pipelines at boot, 1 to 4, below the title's priority";
    POOL_BACKING: Enum = "anon", Host, Experimental, Value,
        "Pools: anon; file = temp files, outside the footprint; file:<MiB> large ones; file-below:<MiB> small ones; ,clean";
    QUEUE_YIELD: Bool = "on", Host, KillSwitch, UnlessZero,
        "The title's job queue gives its core away while it waits for another thread's push; 0 = it spins; needs a new lift";
    SAVES_KEPT: Int = "0", Host, Experimental, Value,
        "Copies of the game's saves, one per start that finds them changed: so many of the newest stay, and the last day's";
    SOUND_CALLS: Bool = "on", Host, KillSwitch, UnlessZero,
        "iPhone: 0 = after a call, an alarm, Siri or a changed output nothing opens the sound again, and the title's stands";
    SOUND_HALTS: Bool = "on", Host, KillSwitch, UnlessZero,
        "0: after the app was held up the title is asked for the sound of that time too, which the device throws away, as before";
    SOUND_REPEATS: Bool = "off", Host, Diagnostic, OnlyOne,
        "1: logs every 10 s how many decoded sound packets were decoded in the minute before too (what keeping them saves)";
    SOUND_ROUND_MS: Int = "the title's", Host, Experimental, Value,
        "Milliseconds between the starts of two rounds of the title's sound work, up to 100; title or 0 = its own 15";
    SOUND_STOPPED_SKIP: Bool = "off", Host, Experimental, OnlyOne,
        "1: a sound packet that waits for the decoder when the title stops its sound is not decoded (its result is unused)";
    SOUND_STORE_MB: Int = "24", Host, Experimental, Value,
        "MiB (24 at most) for decoded sound packets, given again to the same sound without decoding; 0 = all are decoded";
    SOUND_TAKE_OVER: Bool = "off", Host, Experimental, OnlyOne,
        "1: a sound's end over its stream's count of 2 commands is taken, not refused (refused, that stream is lost for good)";
    SOUND_XMA_PLAIN: Bool = "off", Host, Experimental, OnlyOne,
        "1: the title's XMA sounds are decoded with the plain loops of before (the same samples, more core time)";
    SPLIT_STREAM_FILE: Bool = "off", Host, Experimental, OnlyOne,
        "1: test 256 MiB files under the 3977 MiB stream pool, requiring CPU and Metal alias checks before use";
    STALL_REPORT: Int = "10 on iOS, else off", Host, Diagnostic, Value,
        "Seconds without progress after which every thread's wait and guest stack is logged, then each 60 s; 0 = off";
    STREAM_BUDGET_MIB: Int = "2048 on iOS, else the title's", Host, Experimental, Value,
        "The title's budget for streamed textures and geometry in MiB, only ever lowered; title = its own (3977 as a Series S)";
    STREAM_GIVE_BACK: String = "2 on iOS, else off", Host, Experimental, Value,
        "Seconds after which a pool page the title's pager let go is given back (file pools); 0 = never; force = untried";
    STREAM_GROW: Int = "off", Host, Experimental, Value,
        "MiB the streaming budget may grow to in play, by 128 while the title refuses and memory has room; serve 2560";
    STREAM_MARGIN_MIB: Int = "0", Host, Experimental, Value,
        "MiB (to 256; try 32) the title's texture levels leave free so that no request is refused; 0 = none; needs a new lift";
    STREAM_POOL_MIB: Int = "unset", Host, Experimental, Value,
        "Lift input: the title's streaming pool and its budgets in MiB, baked into the lift; unset = its own (3977 as a Series S)";
    STREAM_RELIEF: String = "off", Host, Experimental, Value,
        "<s>[,<MiB>]: a frame standing <s> s refused raises the budget a step of MiB (512) at a time up to the pool; serve 10,512";
    STREAM_WAIT_MS: Int = "0", Host, Experimental, Value,
        "Longest wait (ms, to 16; try 4) of the title's streaming thread after a pass that could do nothing; needs a new lift";
    STRIPE_WATCH: Enum = "off", Host, Diagnostic, Value,
        "on or 1: reads command pages and job rings for {x,1,1} words every 10 ms; logs the page's history and GPU writes";
    SUN_HOLD: Int = "off", Host, Experimental, Value,
        "The title's sun shadow maps are drawn in one of every N frames (2 to 8) while the camera is nearly still; 0 = in each";
    TEST_TITLES: List = "config, else none", Host, Stable, Value,
        "Other title folders scanned beside the game folder when a command gets no paths (OS path-list separator)";
    THREAD_CLASSES: List = "on on iOS, else off", Host, Experimental, Value,
        "Thread QoS: io (no I/O throttle), path (frame's waits first, 2027-01-06), load (reads by need), streaming, sound; 0";
    THREAD_LOAD: Int = "30 on iOS, else off", Host, Diagnostic, Value,
        "Seconds between lines naming the busiest threads (0 = off); ,profile: sample the busiest title threads at 67 Hz too";
    TITLE_QOS: Enum = "off", Host, Experimental, Value,
        "Title threads at user-interactive QoS: frame = main and present; all or 1 = workers too; asked = those that ask";
    TITLE_VALUES: List = "unset", Host, Experimental, Value,
        "Numbers held in the title's data: names (sun_min=1e9), @<hex offset>:<f32|i32|u32|u64|u8>=<n>, task:...; off = none";
    TITLE_VALUES_FILE: String = "title-values.txt in Documents on iOS, else unset", Host, Experimental, Value,
        "File with more of them, read again in play when it changes; an item in it wins over the switch's; off = no file";
    TRACE_PLACE: Bool = "off", Host, Diagnostic, Number,
        "Logs the camera's place every 5 s and its drops, the title's distance factors, loading waits and the owner's pad mark";
    UI_SIZE: String = "the title's", Host, Experimental, Value,
        "Size of the title's UI plane and the targets made from it, 16:9, as 2560x1440; title = its own (3840x2160)";
    WORLD_STEP_MS: Int = "the title's", Host, Experimental, Value,
        "Longest step of the title's world in a frame in ms, 67 to 250 (over 100: game library with step_patch.py); 0 = its own";
    WORLD_STEP_WAITS: Int = "0", Host, Experimental, Value,
        "With more reads waiting than this WORLD_STEP_MS is 100 at most (the title's own if 100) till few wait for 1 s; 0 off";
    XMEM_HEAP_POOL_MIB: Int = "unset", Host, Experimental, Value,
        "XMemAllocDefault blocks of at least this many MiB come from pool-backed memory, not the host heap; unset = none";

    // App
    ALLOW_SERIES_X_LOW_MEMORY: Bool = "off", App, Stable, OnlyOne,
        "Allows an explicit Series X request on Macs with less than 24 GB of physical memory when set to 1 (#8)";
    APP_ICON: String = "saved launcher icon", App, Stable, Value,
        "Scripts: ICNS file the staged app bundle uses; empty uses the default icon for that run";
    EMIT_DUMP: String = "unset", App, Deprecated, Value,
        "Directory for every emitted DXIL (with --list) and validator failure dumps from translate (Windows host only)";
    FRAME_DUMP: String = "unset", App, Diagnostic, Value,
        "<seconds>,<file.ppm>: after that many seconds, logs frame and shader counts and saves the last frame as PPM";
    LIFT_ABI_SPILL: Bool = "off", App, Experimental, OnlyOne,
        "Lift input: a call spills only the registers the Windows x64 ABI lets the callee read or change";
    LIFT_DIR: String = "unset", App, Experimental, Value,
        "Folder of the recompiled title units (<name>/lib<name>.dylib, rt/librt.dylib) for the arm64 host";
    LIFT_JOBS: Int = "all cores", App, Stable, Value,
        "Lift input: most worker threads baremetal-recomp uses; lift-all.sh sets it from its jobs argument";
    LIFT_NEON_HELPERS: Bool = "on", App, KillSwitch, UnlessZero,
        "Lift input: bit-exact NEON fast paths for hot vector helpers; 0 uses scalar (#894, #912, expires 7 days after merge)";
    LIFT_TSO: Enum = "ordered", App, Experimental, Value,
        "Lift input: relaxed = 128-bit shared accesses are plain, with a barrier only where x86 ordering needs one";
    LIFT_WRITE_SPILL: Enum = "off", App, Experimental, Value,
        "Lift input: 1 = a spill stores only the registers its function writes; check = stores all and reports a miss";
    LIST_DXIL: Bool = "off", App, Diagnostic, Set,
        "Tool input: translate --list also prints a hash of each translation's DXIL, to compare two builds";
    MESH_PAIRS_OUT: String = "unset", App, Diagnostic, Value,
        "Tool input: directory where translate --mesh-pairs also writes the DXIL of every pass and the pixel program";
    NATIVE_NO_APPNAP: Bool = "off", App, Experimental, Number,
        "Holds a latency-critical activity for the windowed process, including while macOS would apply App Nap (#627)";
    NO_HANG_WATCHDOG: Bool = "on", App, KillSwitch, UnlessZero,
        "Patches out the title's hang watchdog in the known build; 0 keeps the watchdog";
    BOOT_LINKS: Bool = "on", App, KillSwitch, UnlessZero,
        "Links the shader pairs earlier runs linked before the title starts, for 60 s at most (with PREWARM_FIRST); 0 skips it";
    BOOT_LISTS: Enum = "documents on iOS", App, Experimental, Value,
        "Where the lists of what PREWARM_FIRST prepares are kept: Documents, which iOS does not empty; cache: the cache folder";
    PREWARM_FIRST: Bool = "on", App, KillSwitch, UnlessZero,
        "Translates last runs' shaders and builds their compute pipelines before the title starts; 0 skips it";
    PREWARM_YIELD: Bool = "off", Gpu, Experimental, Number,
        "Background shader warm-ups pause while a title thread waits on a translation or a pipeline compile";
    SETTINGS_BINARY: String = "unset", App, Stable, Value,
        "Set by run-native.sh: the binary the in-game Settings window applies a new name or icon to";
    SETTINGS_HUD_PATH: String = "unset", App, Stable, Value,
        "Set by run-native.sh: file holding the saved statistics overlay setting; unset uses StatsHUD beside the icon";
    SETTINGS_ICON_PATH: String = "unset", App, Stable, Value,
        "Set by run-native.sh: the saved app icon (ICNS) the game window and its Settings window use";
    SETTINGS_RESTART_PATH: String = "unset", App, Stable, Value,
        "Set by run-native.sh: file the Settings window writes to ask run-native.sh to start the game again";
    SETTINGS_SCRIPT: String = "unset", App, Stable, Value,
        "Set by run-native.sh: launcher-settings.sh, which the in-game Settings window runs to apply changes";
    SETTINGS_WINDOW_FRAME_PATH: String = "unset", App, Stable, Value,
        "Set by run-native.sh: file holding the saved remember-window-frame setting";
    SETTINGS_WINDOW_MODE: Enum = "windowed", App, Stable, Value,
        "Set by run-native.sh: fullscreen opens the game window in full screen; anything else is windowed";
    START_ROOM_MB: Int = "7000", App, Experimental, Value,
        "iOS app: with fewer MB (10^6) really empty on the phone the start page asks before it starts the game; 0: never";
    STATS_HUD: Bool = "off", App, Stable, Number,
        "Shows the statistics overlay (FPS, CPU, RAM) at the top left of the macOS game window";
    TRAP_TLS: Bool = "off", App, Diagnostic, Set,
        "Lifted runtime: on a trap (rt_trap), also logs the thread's TLS array, its first two slots and first epoch";

    // Loader
    FAULT_STACK: Bool = "off", Loader, Diagnostic, SetNotZero,
        "Logs a fault stack line of unwound return addresses after each first-chance exception's fault line";
    FAULT_GLOBALS: List = "9a631e0 on iOS, else unset", Loader, Diagnostic, Value,
        "Hex RVAs of the main image: at an access violation, logs each pointer there and the 8 qwords it points at";
    OUTPUT: Enum = "unset", Loader, Stable, Value,
        "Title output size: 1280x720, 1664x936, 1920x1080, 2560x1440 or 3840x2160; other values warn";
    PEEK: List = "unset", Loader, Diagnostic, Value,
        "Comma list of hex RVAs: at a first-chance exception, logs those qwords of the faulting image and a call chain";
    RENDER_SCALE: Float = "unset", Loader, Stable, Value,
        "Render scale 0.5 to 1.0 for the title's own upscaler (2/3 without it); out of range warns, ignored";
    RENDER_SCALE_LOW: Float = "unset", Loader, Experimental, Value,
        "Render scale 0.2 to 1.0 without another lift, in place of the lift's RENDER_SCALE; the picture gets softer; 0 = off";
    TRACE_IMPORTS: Bool = "off", Loader, Diagnostic, SetNotZero,
        "Logs every call of every import bound to a host function, with its DLL and name";
    UPSCALER: Enum = "unset", Loader, Stable, Value,
        "Upscaler the title picks: 6 its own, 7 FidelityFX, 9 7 upscaled by MetalFX, 9-check MetalFX compared (#745)";

    // Hle
    AUDIO_DEVICE_BUFFERS: Int = "6 on iOS, else 3", Hle, Experimental, Value,
        "10 ms buffers the CoreAudio queue keeps enqueued, 2 to 16: more ride out a late callback, each adds 10 ms delay";
    AUDIO_LEAD_MS: String = "50-250 on iOS, else 50", Hle, Experimental, Value,
        "Audio a spatial stream keeps queued in ms: <ms> fixed, or <least>-<most>: grows after a dry spell, eases back";
    AUDIO_QOS: Enum = "on on iOS, else off", Hle, Experimental, Value,
        "The title's audio thread and the audio event clock at user-interactive QoS; 0 or off = off, 1 = on";
    DSTORAGE_LOG: Bool = "off", Hle, Diagnostic, Set,
        "Logs DirectStorage staging bytes and per-lane queue counts every 3 s";
    DSTORAGE_REUSE_FILE_INPUT: Bool = "off", Hle, Experimental, OnlyOne,
        "Reuse up to 64 KiB of compressed file input per DirectStorage worker (#627; expires 2026-12-15)";
    DUMP_BCPACK: String = "unset", Hle, Diagnostic, Value,
        "Directory: writes the first 400 BC1/3/4/5 BCPack chunks, packed and as decoded";
    DUMP_DSP: String = "unset", Hle, Diagnostic, Value,
        "Directory: dumps each convolution DSP stream's impulse response and leading audio blocks as f32 files";
    FILMS: Enum = "off", Hle, Experimental, Value,
        "Films from <BAREMETAL_GPK_DIR>/films/films.bin by the video hardware: on = only if its pictures are exact; any; off";
    GPK_CACHE_MB: Int = "32", Hle, Experimental, Value,
        "MiB of unpacked pack data kept between reads, all packs together; over 32 also streams stored alone as xz; 0 = none";
    GUESS_DSP: Bool = "off", Hle, Experimental, Set,
        "Values combine (ir,suspend): ir = reverb from the title's IR; suspend = title suspend notice (not DSP); else synthetic";
    HANDLES_RWLOCK: Bool = "on", Hle, KillSwitch, UnlessZero,
        "Handle lookups take a shared lock so the title's threads read in parallel; 0 uses the exclusive lock (#824)";
    HOST_MEMORY_COPIES: Enum = "auto", Hle, Experimental, Value,
        "memcpy, memmove, memset of the title's own vcruntime140.dll from the host: on, off; auto = on with TEXTURE_WRITE_WATCH";
    INFLATE_AT_ONCE: Bool = "off", Hle, Experimental, OnlyOne,
        "zlib streams of the archives by libdeflate, which takes a stream whole; what it refuses goes to the one before";
    INPUT_LATCH: Bool = "off", Hle, Experimental, Value,
        "Holds pad presses and releases between two readings into the next; empty, 0 or off (trimmed) is off";
    KEYS: List = "unset", Hle, Stable, Value,
        "Scripted input: <seconds>:<key>,... holds each key 0.2 s at that time after input starts";
    KEYS_FILE: String = "unset", Hle, Stable, Value,
        "File path: each key name appended while the title runs is held 0.2 s (live input for headless runs)";
    MOUSE: String = "unset", Hle, Experimental, Value,
        "#611, ends 14 days after merge: 1 gives the title a mouse; only also drops the stand-in pad; empty or 0 is off";
    MOUSE_LOOK: Bool = "on", Hle, Stable, Number,
        "#611: captured mouse drives the stand-in pad while the physical controller is idle";
    MOUSE_LOOK_SENSITIVITY: Float = "0.025", Hle, Stable, Value,
        "#611: positive stick deflection per mouse delta unit", requires MOUSE_LOOK;
    MUTE: Bool = "off", Hle, Stable, Number,
        "Plays no sound: the title's audio is mixed at the device clock and dropped, as with no audio device";
    OFFLINE_GAPS: Enum = "off", Hle, Experimental, Value,
        "Offline, at data the packs lack: on = a movie ends or goes dark, other reads wait; length = dark to its end; wait";
    OFFLINE_GAPS_ASKER: Bool = "off", Hle, Experimental, Number,
        "Knows the movie library's reads from others, for clips outside movies.rpf without a first page", requires OFFLINE_GAPS;
    PACK_PAGES: Int = "8", Hle, Experimental, Value,
        "4 KB pages of each pack's entry table kept in memory, 8 to 1024. 256: about 8 MB with old packs, 40 MB with new ones";
    PACK_UNSHOWN: Bool = "off", Hle, Experimental, OnlyOne,
        "Streams in <pack folder>/gpk-unshown.bin (texture levels never shown) are not read; sets TEXTURE_DROP_TOP_MIP=2,retained";
    READ_CACHE: String = "unset", Hle, Experimental, Value,
        "<dir>:<prefix>: keeps 64 KiB DirectStorage read blocks of files under <prefix> in <dir> across runs";
    REPORT_HDR: Bool = "off", Hle, Experimental, OnlyOne,
        "Reports HDR to the title and presents 10-bit output as PQ/BT.2020";
    STICK_DEADZONE: Float = "unset", Hle, Experimental, Value,
        "Stick dead zone share from 0 to below 0.9; empty, 0 or off disables it; other values warn";
    TRAP_COMMAND_PAGES: Int = "off", Hle, Diagnostic, Value,
        "1 makes a GPU command page the title gave back read-only and logs what stores into it; 2 also the pool's mapping";
    TRACE_COMMAND_PAGES: Int = "off", Hle, Diagnostic, Value,
        "Milliseconds between looks at the lists in the title's GPU command pages; a link written over is logged";
    TRACE_DSP: Bool = "off", Hle, Diagnostic, Set,
        "Logs the first 8 floats of each convolution DSP stream's own impulse response at activation";
    TRACE_DSTORAGE_FILES: Bool = "off", Hle, Diagnostic, Set,
        "Logs per source file the DirectStorage request count and bytes, at the first and each power of two";
    TRACE_FILES: Bool = "off", Hle, Diagnostic, Set,
        "Logs each CreateFile path and access mask, and each ReadFile, on the macOS file host";
    TRACE_HANDLES: Bool = "off", Hle, Diagnostic, Set,
        "Logs handle creation, semaphores and title thread exit, and turns on handle wait/release tracking";
    TRACE_OWNERS: Bool = "off", Hle, Diagnostic, Set,
        "Keeps the owners of physical-page views and logs when two owners come to share pages";
    TRACE_PAGE_MOVES: List = "unset", Hle, Diagnostic, Value,
        "Comma list <address>:<len> (hex): pages coming to or leaving these logged with their other and earlier addresses";
    TRACE_RESUME: Bool = "off", Hle, Diagnostic, Set,
        "Prints rip, return address and rsp each time an exception resumes at an unwound context";
    WASAPI_WAV: String = "unset", Hle, Diagnostic, Value,
        "Path of a float WAV file that records all audio the title sends to the audio device";
    WATCH_BAD_JOB: Int = "off", Hle, Diagnostic, Value,
        "1 to 600 (once seconds): a job the job runner calls through 0x100000000 is skipped and reported; the run goes on";
    WATCH_CHANGES: List = "unset", Hle, Diagnostic, Value,
        "Comma list <address|image+offset>:<len>[:<first N>]: read every 1 ms, each change logged with the threads that ran";
    WATCH_HALVES: List = "unset", Hle, Diagnostic, Value,
        "Comma list image or <address|image+offset>:<len>, each [@<MiB/s>]: pointers whose low half became 0 logged";
    WATCH_HANDLE: Int = "unset", Hle, Diagnostic, Value,
        "Hex handle (0x optional) whose waits and releases are logged with the caller chain; 0 or junk is none", requires TRACE_HANDLES;
    WATCH_IMAGE_POINTERS: Int = "off", Hle, Diagnostic, Value,
        "Seconds between scans of the title's data for pointers into its image; one whose low half is zeroed is logged";
    WATCH_RECORDS: List = "unset", Hle, Diagnostic, Value,
        "Comma list <address|image+offset>:<len>[@<MiB/s>]: resident pages scanned for new {0x100000000, x<<32|1} records";
    WATCH_WORDS: List = "unset", Hle, Diagnostic, Value,
        "Title words logged every 5 s: <address or image+offset>[*][:<qwords>],...; * logs the words a pointer there points to";
    WATCH_WRITES: List = "unset", Hle, Diagnostic, Value,
        "Stores into title memory no pool backs, logged from boot: <address|image+offset>:<len>[:<first N>],...; then new code";
    XMA_DUMP: String = "unset", Hle, Diagnostic, Value,
        "Directory where the context words and input buffer of the first 32 enabled XMA voices are saved";
    YIELD_NAP_US: Int = "250 on iOS, else 0", Hle, Experimental, Value,
        "Microseconds each Sleep(0)/SwitchToThread naps after 128 yields in a tight loop (the title's fence wait); 0 = yield";

    // Gpu
    AMBIENT: Enum = "1, 0 with BVH_BUILDER", Gpu, Stable, Value,
        "Stand-in indirect light while the ray-tracing builder is off: 1, estimate (radiance cache), 0 off (#54)";
    AMBIENT_AIR: Float = "1.5", Gpu, Stable, Value,
        "Estimate mode: cap on atmospheric scattering, as a multiple of ambient light; 0 skips the scattering pass (#54)", requires AMBIENT;
    AMBIENT_AIR_PASS: String = "unset", Gpu, Stable, Value,
        "Estimate mode: <hash>:<sgpr>.<entry> of the pass that writes the scattering volume; unset matches by name (#54)", requires AMBIENT;
    AMBIENT_FAST: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "Ambient passes ride the lock-free list-local recording; 0 records them under the title lock (#824)";
    AMBIENT_FLOOR: Float = "0.1", Gpu, Stable, Value,
        "Estimate mode: least light, as a fraction of ambient light, when few bright surfaces are visible (#54)", requires AMBIENT;
    AMBIENT_KEEP: Bool = "on", Gpu, Stable, UnlessZero,
        "Keeps the title's own indirect light (the sky outdoors) where it is brighter; 0: the stand-in replaces it (#54)", requires AMBIENT;
    AMBIENT_KEEP_CAP: Float = "16", Gpu, Stable, Value,
        "Keep mode: luminance cap on the kept indirect light, as a multiple of ambient light; 0 leaves it uncapped (#54)", requires AMBIENT_KEEP;
    AMBIENT_LEVEL: Float = "0.6", Gpu, Stable, Value,
        "Intensity of the stand-in light when the sky is not followed; scales the floor in estimate mode (#54)", requires AMBIENT;
    AMBIENT_PASS: String = "per pipeline profile", Gpu, Stable, Value,
        "<hash>:<sgpr>.<entry> or <hash>:r<slot>.<entry> of the pass that writes indirect diffuse light (#54)", requires AMBIENT;
    AMBIENT_RADIANCE_PASS: String = "unset", Gpu, Stable, Value,
        "Estimate mode: <hash>:<sgpr>.<entry> of the pass that updates the radiance cache; unset matches by name (#54)", requires AMBIENT;
    AMBIENT_REFLECT: Float = "0.5", Gpu, Stable, Value,
        "Bound on the reflection history, as a multiple of ambient light; 0 turns both reflection bounds off (#54)", requires AMBIENT;
    AMBIENT_REFLECT_FLOOR: Float = "0.15", Gpu, Stable, Value,
        "Least reflection, as a multiple of ambient light, capped at BAREMETAL_AMBIENT_REFLECT (#54)", requires AMBIENT;
    AMBIENT_REFLECT_KEEP: Float = "4", Gpu, Stable, Value,
        "Keep mode: reflections may add this many times the kept light's excess over the stand-in; 0: none (#54)", requires AMBIENT_KEEP;
    AMBIENT_REFLECT_PASS: String = "per pipeline profile", Gpu, Stable, Value,
        "<hash>:<sgpr>.<entry> of the pass that last writes the reflection history; unset in estimate mode (#54)", requires AMBIENT;
    AMBIENT_SHADE: List = "1,0.6,0.1,0.45", Gpu, Stable, Value,
        "strength,radius,near,tan_half_fov of the depth shading in creases; strength 0 turns it off (#54)", requires AMBIENT;
    AMBIENT_SKY: List = "0.36,0.05,0.4", Gpu, Stable, Value,
        "gain,minimum,power of the light sampled from the sky reflection image; off uses the fixed level (#54)", requires AMBIENT;
    AMBIENT_SKY_PASS: String = "per pipeline profile", Gpu, Stable, Value,
        "16-digit pixel shader hash of the draw that writes the sky reflection image; unset in estimate mode (#54)", requires AMBIENT;
    ARGS_MEMO: Bool = "off", Gpu, Experimental, SetNotZero,
        "A root view's buffer, GPU address and pool view pair are kept until the pool table changes, not looked up per command";
    ALPHA_LIGHT: Float = "unset", Gpu, Experimental, Value,
        "Scales the alpha-light volume with the ray-tracing builder off: 0 clears it, 1 leaves it alone (#627)";
    ATOMIC_LOCKS: Enum = "auto", Gpu, Experimental, Value,
        "0 or 1 forces 64-bit image atomics under lock words; unset or other: on when the GPU lacks them";
    BAKE_SOURCES: Bool = "on", Gpu, KillSwitch, Number,
        "Before draws that index heap textures from constants, makes, shows and reads those textures; 0 turns off";
    BAKE_RESCAN_AGE: String = "off", Gpu, Experimental, Value,
        "N (1-63): the bake scan skips held segments scanned in the last N submissions; verify: scans all, counts misses";
    BAKE_HELD_ONCE: String = "1", Gpu, Experimental, Value,
        "1: the bake scan reads a held segment once and reuses what it found for 64 submissions; verify: scans all, counts misses";
    BAKE_HELD_WIDE_HASH: Enum = "off", Gpu, Experimental, Value,
        "1 widens held record and buffer hashes. verify compares legacy hashes (#681, expires 14 days after merge)", requires BAKE_HELD_ONCE;
    BAKE_SCAN_FAST: Enum = "off", Gpu, Experimental, Value,
        "1 speeds up bindless bake scans and per-frame name checks. verify compares legacy (#1, expires 2026-12-17)";
    EMPTIED_TABLES: Bool = "on", Gpu, Experimental, UnlessZero,
        "Before draws, shows again textures emptied as covered whose table entries a shader reads; 0 leaves them black", requires BAKE_SOURCES;
    ENCODE_DEDUP: Bool = "off", Gpu, Experimental, SetNotZero,
        "Metal encoders skip root-argument bytes, vertex buffers, index-type words and resource uses an encoder already holds";
    ENTRY_CACHE: String = "off", Gpu, Experimental, Value,
        "1: a buffer view's pool lookup and entry words are kept per ticket and pool generation; verify: counts misses";
    ENSURE_FAST: Enum = "off", Gpu, Experimental, Value,
        "1 uses a dense per-heap ensure memo with hoisted borrows. verify compares legacy (#1, expires 2026-12-17)";
    ENSURE_MEMO: String = "1", Gpu, Experimental, Value,
        "1: the bake skips a heap entry its last pass left shown and unchanged, for 16 submissions; verify: counts misses";
    BARRIER_FENCE: Enum = "unset", Gpu, Experimental, Value,
        "Form of LDS+UAV group barriers: combined, lds or split; unset or empty keeps the translator's own";
    BARRIER_LEGACY_READ_ONLY: Bool = "off", Gpu, Experimental, OnlyOne,
        "Elides legacy barriers between read-only resource states on the native Metal path (#627)";
    BARRIER_OWNERSHIP: Bool = "off", Gpu, Experimental, Number,
        "Enhanced texture barriers from UNDEFINED or with DISCARD mark the texture GPU-owned, so no stale upload";
    BIAS_AS_GRADIENTS: Enum = "auto", Gpu, Deprecated, Value,
        "0 or 1 forces biased compute samples as gradient samples; unset or other: on under Wine (Windows host only)";
    BUFFER_FAST: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "Fast buffer path in the host-lock pass and the Metal heap; 0 restores the old path";
    BVH_BUILDER: Bool = "off", Gpu, Experimental, Number,
        "Runs the title's ray-tracing structure builder, its atomics fenced (#920); off, ray tests use the empty scene fallback";
    CLOCK_SLOW: Float = "1.0", Gpu, Diagnostic, Value,
        "Guest clock rate, for example 0.25 for quarter speed; a non-number or a value <= 0 keeps 1.0";
    CLOCK_SLOW_AFTER: Float = "0", Gpu, Diagnostic, Value,
        "Seconds of real guest time before CLOCK_SLOW scaling starts", requires CLOCK_SLOW;
    COLD_HEAP_EVICT: Bool = "off", Gpu, Experimental, OnlyOne,
        "Over the texture budget, also evicts textures heap entries still name once idle and retired on the GPU";
    CONSOLE_COMPUTE: Bool = "off", Gpu, Experimental, Number,
        "Answers the console compute pipeline method 0x218 even when CONSOLE_PIPELINES=0";
    CONSOLE_PIPELINES: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "Answers the console pipeline methods; 0 returns E_NOTIMPL so the title uses stream pipelines";
    COVERED_CLEAR: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "Clears heap entries of a copy a newer placed view covers; 0 keeps them";
    COVERED_HOLD_MIB: Int = "0", Gpu, Experimental, Value,
        "Covered copies stay shown in this many MiB, those unused longest as small ones (128 to try; TEXTURE_MARKS=1); 0: off";
    COVERED_KEEP_KIB: Int = "0", Gpu, Experimental, Value,
        "Covered copies of at most this many KiB keep their entries (16 to try; needs TEXTURE_MARKS=1); 0: none do";
    DEBUG_DEPTH_ALWAYS: List = "unset", Gpu, Diagnostic, Value,
        "Comma list of shader hash suffixes, `+w` also writes depth: their pipelines draw with depth test ALWAYS";
    DEBUG_FILL_INPUT: String = "unset", Gpu, Diagnostic, Value,
        "`<hash>:<slot>.<entry>:<byte>`: fills that compute shader's input texture with the byte before each dispatch";
    DEBUG_NO_DEPTH: Bool = "off", Gpu, Diagnostic, Set,
        "Disables the depth test of pipelines with guessed state";
    DEBUG_NO_DEPTH_ATTACH: Bool = "off", Gpu, Diagnostic, Set,
        "Binds render targets without their depth attachment";
    DEBUG_ONLY_INDEXED: Bool = "off", Gpu, Diagnostic, Set,
        "Drops every non-indexed draw, so targets hold only the indexed (content) draws";
    DENSE_ENTRIES: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0 restores the old sparse per-entry heap state, quick buffer mirrors and Metal ownership slab";
    DESCRIPTOR_BATCH_SYNC: Enum = "off", Gpu, Experimental, Value,
        "1 batches raw descriptor writes per submission. check compares ordered sync (#537, expires 2026-12-15)";
    DEPTH_TWIN_VIEWS: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: limits writable depth twins to mip 0 and identity shader mappings (#528, expires 7 days after merge)";
    DEPTH_TWINS: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0 disables colour twins of depth planes for unordered views and later colour reads";
    DRAIN_DEFERRED_FAST: Enum = "off", Gpu, Experimental, Value,
        "1 batches deferred view_records lookups and skips superseded slot mirrors (#1, expires 2026-12-17)";
    DEPTH_EXPORT_TARGET: Bool = "off", Gpu, Experimental, Number,
        "1: a pipeline whose pixel program exports depth into no depth target is made, its pass given one never stored";
    DSV_SUBRESOURCES: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: draws use base depth and clears reject non-base views (#528, expires 7 days after merge)";
    DUMP_ALL_SHADERS: Bool = "off", Gpu, Diagnostic, Set,
        "Writes every translated shader container to the DUMP_REFUSED folder, not only refused ones", requires DUMP_REFUSED;
    DUMP_DESC: Bool = "off", Gpu, Diagnostic, Set,
        "Dumps the first shaderless pipeline descriptions and the bytes behind their pointers to stderr";
    DUMP_DESC_DIR: String = "unset", Gpu, Diagnostic, Value,
        "Folder: writes guessed pipelines' register images and dumped description blobs as .bin files";
    DUMP_PRESENTS: List = "unset", Gpu, Diagnostic, Value,
        "`<dir>,<frame>[,...]`: writes each plane of each listed present (PPM, overlays' alpha as PGM) after GPU completion";
    DUMP_REFUSED: String = "unset", Gpu, Diagnostic, Value,
        "Folder: writes each shader container the native host cannot translate as <stage>_<hash>.bin";
    DUMP_STATE: Bool = "off", Gpu, Diagnostic, Set,
        "Also dumps the bytes behind the host pointers at the end of each stage slot", requires DUMP_DESC;
    DUMP_TARGETS: List = "unset", Gpu, Diagnostic, Value,
        "`<dir>,<seconds>[,<every>]`: writes drawn colour targets as images once (or every N s) after that time", requires TRACE_TARGETS;
    DUMP_TITLE: List = "unset", Gpu, Diagnostic, Value,
        "`<dir>,<seconds>,...`: at each time, writes the title memory behind drawn 8-bit colour targets as images", requires TRACE_TARGETS;
    ENTRIES_BITS: Enum = "1", Gpu, Experimental, Value,
        "1 walks the twin tables of a heap by a bit per held slot, not slot by slot; verify: both, counts differences";
    ENTRIES_PAGE_LIVE: Enum = "1", Gpu, Experimental, Value,
        "1 skips empty pages in descriptor entry walks. verify compares ordered visits (#537, expires 2026-12-16)";
    FAST_HASH: Enum = "1", Gpu, Experimental, Value,
        "1 uses multiply hashing for hot GPU cache and residency lookup keys (#537, expires 2026-12-16)";
    FENCE_LAG_MS: Int = "unset", Gpu, Diagnostic, Value,
        "Milliseconds GetCompletedValue reports a fence's value late (at most 1000): a test for values that run ahead";
    FOLLOW_CHANGED: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0 re-tests every heap view over title memory, not only views over ranges the pool table changed";
    FOLLOW_POOL_VIEWS: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0 stops following heap buffer views of a pool run when the title maps other pool pages under them";
    GFX_PAGE_TABLE: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0 refuses described graphics pipelines whose shaders read title memory at computed addresses";
    // Expires 14 days after merge (#46).
    GUEST_DESCRIPTORS: Enum = "0", Gpu, Experimental, Value,
        "1: buffer views carry their console descriptor in the heap slot for a GPU pass; verify: check with the CPU mirror (#46)";
    GUEST_PAGE_LIMIT: Int = "0", Gpu, Experimental, Value,
        "With GUEST_DESCRIPTORS=1 keep larger buffer views on CPU. Count 64 KiB pages touched, 1 to 2048. Zero disables the limit";
    GUESS_BLEND_ONLY: Bool = "off", Gpu, Diagnostic, Set,
        "Guessed pipeline state takes only the blend from the register image; the rest stays guessed", requires GUESS_GRAPHICS;
    EXPOSURE_REALTIME: Bool = "off", Gpu, Experimental, OnlyOne,
        "Steps the auto-exposure shader by the recent present interval (#627)";
    MESH_GROUPS_MAX: Int = "unset", Metal, Experimental, Value,
        "Most threadgroups a mesh draw's indirect record may ask for, or it draws nothing; unset or 0: 2^22, as dispatches";
    GPU_FAULT_STOPS: Enum = "on on iOS, else off", Metal, Experimental, Value,
        "A command buffer that hangs or faults the GPU stops it: nothing owed is paid, nothing more committed; 0 = pay and go on";
    GPU_REVOKED_PAYS: Bool = "off", Metal, Experimental, OnlyOne,
        "1: after iOS revokes the GPU, failed command buffers' fences and value writes are still paid on the CPU, as before";
    GRAPHICS_BUDGET_MS: Int = "unset", Gpu, Experimental, Value,
        "Limits non-screen Metal graphics pipeline waits per frame after frame 300 (milliseconds, #627)";
    GUESS_GRAPHICS: Bool = "off", Gpu, Experimental, Set,
        "Builds slot 0x1c8 pipelines from their shader pieces with guessed state instead of no shaders";
    HOLD_LIMIT: Int = "unset", Gpu, Experimental, Value,
        "Seconds a held queue head waits before its wait is broken; unset, 0 or not a number: never";
    IMAGE_FORMATS: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: disables the additional integer, SNORM and signed BC image formats (#528, expires 7 days after merge)";
    KEPT_WORK: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "Work not done in every picture (tiles, ground pages) finds its textures whole and read again; 0: known tiles only";
    LAST_VALUE_WRITE: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: runs each value write (the title's GPU markers), also those a later one of its submission writes over";
    LIST_BINDS_LOCAL: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0 records binds under the title lock; targets: target binds, clears leave it; queue: copies, creations too, 2027-01-06";
    LIST_LOCAL: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0 restores list recording under the title lock instead of the list-local path";
    LOAD_BEFORE_WRITE: Bool = "on", Gpu, KillSwitch, Number,
        "A GPU-writable texture made after a submission's sync takes its first upload before that submission's work";
    MAGENTA: Bool = "off", Gpu, Diagnostic, Set,
        "Fills new render targets with magenta, so a target never drawn into stays magenta";
    MEMORY_TABLE_FAST: Enum = "off", Gpu, Experimental, Value,
        "1/verify: off-runs by run; runs/runs-verify/runs-submission skip builds; +-patch/-patch-verify: patch (table_patch.rs)";
    MESH_FIT: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0 leaves an over-limit linked mesh program as linked, so it is refused as before";
    MESH_OVER_LIMIT: Bool = "off", Gpu, Diagnostic, OnlyOne,
        "1 bypasses the guard that refuses mesh outputs above 32,768 bytes before conversion";
    METAL_TEXTURE_BUDGET_MB: Int = "unset", Gpu, Experimental, Value,
        "MiB of sampled host texture copies (not targets or depth) to keep; past it, least recently used first; 0: none";
    TEXTURE_WIRED_CEILING_MB: Int = "8192 on iOS, else unset", Gpu, Experimental, Value,
        "MiB of system wired memory past which the texture budget comes down by the excess; 0 or not a number: off";
    WIRED_ROOM_MB: Int = "unset", Gpu, Experimental, Value,
        "Wired memory past its ceiling counts only as far as less than this many MiB are free or in file pages; serve 1280";
    TABLE_AHEAD: String = "0", Gpu, Experimental, Value,
        "Entries past a checked descriptor table whose views are prefetched (16; 16,slots: the heap's own state too); 0: none";
    TABLE_REACH: Enum = "floor", Gpu, Experimental, Value,
        "declared: a bound table is checked as far as its shaders declare it, not at least 16 entries; check: counts the rest";
    TYPED_VIEWS: Enum = "program", Gpu, Experimental, Value,
        "entry: textures only for table entries a program opens as typed buffers; entry,quick: the others take the quick path";
    BUDGET_RECOUNT: Int = "256", Gpu, Experimental, Value,
        "Submissions between counts of the copies the budget cannot give up; 64 at once when copies moved 32 MiB; 64: before";
    TEXTURE_SHRINK_FAR_OVER: Int = "unset", Gpu, Experimental, Value,
        "% over the texture budget past which shown textures idle 16 submissions shrink at once (expires 14 days after merge)";
    MIRROR_BATCH: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0 mirrors each descriptor of a range one at a time instead of as a batch";
    MIRROR_CACHE: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0 disables the bounded descriptor-content cache, so each changed slot is decoded again";
    MIRROR_KEEP: Enum = "0", Gpu, Experimental, Value,
        "1: descriptor snapshots, image slots outlive pool edits off their pages; verify compares (expires 14 days after merge)";
    STRICT_SAMPLED: Bool = "off", Gpu, Experimental, OnlyOne,
        "1 checks sampled image tickets and clears a mismatched sampled image on a failed replacement with REMIRROR=ranges";
    SAMPLED_REPLAY: Bool = "off", Gpu, Experimental, OnlyOne,
        "1 reuses read-only sampled image descriptors across slots after disjoint mapping changes with REMIRROR=ranges";
    DISJOINT_SLOTS: Bool = "off", Gpu, Experimental, OnlyOne,
        "1 keeps eligible plain buffer and trimmed texture slots when mapping changes miss their pages with REMIRROR=ranges";
    MIRROR_CACHE_LIMIT: Int = "8192", Gpu, Experimental, Value,
        "Entries in the descriptor-content cache; unset, 0 or not a number gives 8192";
    MIRROR_DEFER: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0 takes the title lock at each device descriptor creation and copy instead of deferring it";
    NAMES_LEND: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0 asks for every texture a piece of work names again as it runs, without what is remembered (expires 2027-01-06)";
    NAMES_ONCE_A_FRAME: Enum = "1", Gpu, Experimental, Value,
        "1: scan texture names once a frame, reuse them after; verify: also full scan (#912, expires 2026-12-17)";
    NAMES_SKIP_PROTECTED: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0 restores the old names-path test that counts every covered copy, heap-read or not";
    NARROW_WAVES: Enum = "auto", Gpu, Deprecated, Value,
        "`0` or `1` turns 32-lane runs of wave64 programs off or on; else on only under Wine (Windows host only)";
    NATIVE_F16: Bool = "off", Gpu, Experimental, Number,
        "1: 16-bit float multiply-adds as one native half operation (#708, expires 14 days after merge); in the shader cache key";
    NO_COMM_WAVES: Bool = "off", Gpu, KillSwitch, Number,
        "Turns off the communicating multi-wave fallback of the translator; part of the shader cache key";
    NO_CPU_WARN: Bool = "off", Gpu, Stable, SetNotEmptyNotZero,
        "Turns off the background monitor that warns when other processes compete for the CPU";
    NO_IF_CONVERT: Bool = "off", Gpu, KillSwitch, Number,
        "Turns off the translator's acyclic if-conversion fallback; part of the shader cache key";
    NO_SHADER_CACHE: Bool = "off", Gpu, KillSwitch, SetNotEmptyNotZero,
        "Turns off the on-disk cache of native shader translations and Metal libraries";
    TRANSLATION_MAP: String = "unset", Gpu, Experimental, Value,
        "Folder of translations the PC made, read before translating (unset: Documents/translations on iOS)";
    NO_SHADER_PREWARM: Bool = "off", Gpu, KillSwitch, SetNotEmptyNotZero,
        "Turns off translating registered shaders ahead of use on the prewarm threads";
    NO_SYNC_LOOPS: Bool = "off", Gpu, KillSwitch, Number,
        "Turns off the translator's synchronized-loop fallback; part of the shader cache key";
    OWN_LIGHT: String = "off", Gpu, Experimental, Value,
        "Folder (in Documents on iOS) with plan.txt and Metal source: title passes left out, ours in their place; read in play";
    NOTE_WRITTEN_FAST: Enum = "off", Gpu, Experimental, Value,
        "1 skips duplicate unordered key writes per submission. verify compares legacy (#1, expires 2026-12-17)";
    NOTE_WRITTEN_MEMO: Enum = "1", Gpu, Experimental, Value,
        "1 decodes unordered-access keys in place, cached for clean tables; verify compares ordered keys (#537, exp. 2026-12-16)";
    PAIRED_WAVES: Bool = "on", Gpu, KillSwitch, Value,
        "0 (spaces trimmed) turns off the paired lockstep retry for compute groups of several waves";
    PASS_TIMING_BY_PROGRAM: Bool = "off", Gpu, Diagnostic, Set,
        "Ends a compute pass where the program changes, so pass timing ranks programs, not passes";
    PLACED_AGAIN: Bool = "off", Gpu, Experimental, OnlyOne,
        "Reads a placed texture description again at the next submission when its memory differs from the host copy";
    PLACED_SHARE: Bool = "off", Gpu, Experimental, Number,
        "A placed view over GPU-written texture memory shows that texture when one host texture can show both";
    PLAIN_READS: Bool = "on on iOS, else off", Gpu, Experimental, Value,
        "Reads title memory pools show by copies from the pools' own mappings, no kernel call; 0 = off (#704, review 2026-12-23)";
    POOL_MAP_SIGNATURE: Enum = "off", Gpu, Experimental, Value,
        "1: one hash per resolved mapping; range: signatures kept till the change log meets them; verify, range-verify compare";
    DISPLAY_MODE: String = "auto", Gpu, Experimental, Value,
        "<w>x<h>: the size of the display mode the host reports to the title; unset: 3840x2160, on iOS 1280x720";
    POOL_CHUNK_MB: Int = "64", Gpu, Experimental, Value,
        "With pool windows, MiB of a pool that one view for address-computing shaders shows; 128 if the view pairs run out";
    POOL_PAGES_GAP_KB: Int = "0", Gpu, Experimental, Value,
        "With BAREMETAL_POOL_PAIRS=pages, KiB of CPU-only pages a view goes over to hold the next GPU pages: fewer, longer views";
    PAGE_VIEW_GROUPS: Enum = "1", Gpu, Experimental, Value,
        "1: page views redo only changed groups of mappings, whatever pieces the CPU has; verify: whole walk too; 0: as before";
    POOL_PAGES_HIDE: List = "cpu,free", Gpu, Experimental, Value,
        "With BAREMETAL_POOL_PAIRS=pages, pages left without a view: cpu (mapped for the CPU only), free (a pager's), or none";
    POOL_TEXTURE_PAGES: Bool = "off", Gpu, Experimental, Number,
        "With BAREMETAL_POOL_PAIRS=pages, 1: pool pages only sampled textures lie on get no GPU view (it reads host copies)";
    POOL_TEXTURE_PAGES_OWNED: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "With POOL_TEXTURE_PAGES=1: only textures that still own their memory and pages nothing reads as a buffer; 0: all";
    POOL_TEXTURE_PAGES_RECUT: Bool = "off", Gpu, Experimental, Number,
        "With POOL_TEXTURE_PAGES=1, 1: runs already made are cut again when the title's count changes (kept buffers pile up)";
    POOL_PAGES_KEEP: Bool = "off", Gpu, Experimental, Number,
        "With BAREMETAL_POOL_PAIRS=pages, 1: a run of pages keeps its view and buffer for good, also when its pages go";
    POOL_PAGES_SHOW: Enum = "mapped on iOS, else written", Gpu, Experimental, Value,
        "With POOL_PAIRS=pages, which mapped pages get a view: mapped (all the GPU can reach) or written (a scan found data)";
    POOL_PAIRS: Enum = "live", Gpu, Experimental, Value,
        "With pool windows, what address-computing shaders get views of: live, graphics, commands, pages or all chunks";
    POOL_PAIRS_IDLE: Int = "0", Gpu, Experimental, Value,
        "With BAREMETAL_POOL_PAIRS=commands, frames a chunk keeps its view after the last command that used it; 0: for good";
    POOL_RELEASE_GONE_RUNS: Bool = "off", Gpu, Experimental, Number,
        "With POOL_PAIRS=pages, 1: a gone run's buffer goes once no heap entry names it and its work is done";
    POOL_RELEASE_REWRITE: Enum = "off", Gpu, Experimental, Value,
        "With POOL_RELEASE_GONE_RUNS, 1 rewrites at GPU idle and paced waits for over 64 MiB and normally 500 ms";
    POOL_RUNS_CUT_AT_WORLD: Bool = "off", Gpu, Experimental, Number,
        "With POOL_RUNS_IDLE=<frames>: pages the loading left and the world did not mark in its first 8 frames go then";
    POOL_RUNS_IDLE_LOADING: Bool = "off", Gpu, Experimental, Number,
        "With POOL_RUNS_IDLE=<frames>: loading-screen frames count too, so runs go during loading (the world reads zeros first)";
    POOL_RUNS_IDLE_BURST: Bool = "off", Gpu, Experimental, Number,
        "With POOL_RUNS_IDLE_LOADING: every page's run is made again for the world's first frame (past the working set at p3977)";
    POOL_RUNS_IDLE_STREAM_ONLY: Bool = "off", Gpu, Experimental, Number,
        "With POOL_RUNS_IDLE=<frames>: only the stream pool's idle runs go (what the GPU only reads), no other pool's";
    POOL_RUNS_LONGEST_MB: Int = "unset", Gpu, Experimental, Value,
        "MiB a run of pool pages may be at most, below the pool's own: a used run is wired whole; unset or 0: none";
    POOL_TRACE: String = "unset", Gpu, Diagnostic, Value,
        "File the pool runs' policy inputs go to, for a replay on a PC; relative: under Documents (logs/pool); ,cap=<MiB>";
    POOL_RUNS_IDLE: String = "off", Gpu, Experimental, Value,
        "POOL_PAIRS=pages: shaders mark runs (measure); <frames> lets runs unmarked that long go; ,wired no grace; ,same remaps";
    POOL_RUNS_VIEWED: Enum = "stream", Gpu, Experimental, Value,
        "With POOL_RUNS_IDLE=<frames>: pages under the title's buffer views stay: stream (that pool's), all, or off";
    POOL_RUNS_LOOK: Int = "1", Gpu, Experimental, Value,
        "With POOL_RUNS_IDLE: frames between two reads of the shaders' marks, 1 to 8; 8: as before (a page black that long)";
    POOL_WINDOW_MB: Int = "auto", Gpu, Experimental, Value,
        "MiB of a title pool one GPU buffer shows (a power of two), so less is pinned; 0: whole pools; unset: 32 on iOS";
    PRESENT_DELAY_MS: Int = "unset", Gpu, Diagnostic, Value,
        "Milliseconds to sleep at every present, to tell frame-driven from time-driven triggers; non-number means 0";
    PRESENT_PLANE: Int = "unset", Gpu, Diagnostic, Value,
        "Index (from 0) of the only display plane to show, which disables plane compositing";
    PREWARM_WORKERS: Int = "auto", Gpu, Experimental, Value,
        "Number of shader prewarm threads; 0 or non-number uses performance cores minus 2, at least 2";
    PROBES_ASYNC: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "Runs the off-lock texture probe reads on a worker thread so the submitting thread does not wait", requires SYNC_PROBES_OFFLOCK;
    PROBE_ONCE_A_FRAME: Bool = "on", Gpu, KillSwitch, Number,
        "Texture probes run in the first submission of each frame only; later ones sync known-dirty textures (Halfwave fork)";
    PROBE_PER_FRAME: Bool = "off", Gpu, Experimental, Number,
        "Hot and blank texture probes share one time budget per presented frame instead of per submission";
    QUICK_BUFFER_CLEANUP: Enum = "off", Gpu, Experimental, Value,
        "1 skips empty metadata cleanup on quick buffer overwrites. verify compares (#537, expires 2026-12-16)";
    QUICK_RUN: Enum = "1", Gpu, Experimental, Value,
        "1 mirrors classified descriptor entries in runs. verify compares against ordered mirrors (#537, expires 2026-12-16)";
    POOL_PAGES_CARRY: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: any change to the pool table empties the index of resolved title pages, not only the pages it changed";
    QUICK_REPLAY: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: a kept descriptor snapshot is replayed by the ordered mirror path, not inside the run that reaches it";
    QUICK_NULL_EMPTY: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: the quick mirror path leaves a slot whose new record is no view showing its earlier buffer view, as before";
    GPU_WRITE_CHECK: Bool = "off", Gpu, Diagnostic, Number,
        "1: logs a writable view bound over title pages that changed since the submission's look at them";
    GPU_WRITE_GUARD: Bool = "off", Gpu, Experimental, Number,
        "1: a root view's run stops where the title's pages stop following the pool's (past it stores drop, reads give 0)";
    RAY_HIT_SKIP: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: runs the title's per-material ray-hit dispatches (zero groups each) while the BVH builder is off, as before";
    RECORD_LOADS: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: reads descriptor table records through kernel calls again instead of plain loads";
    RECT_STAGE_IN: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: refuses rectangle-list pipelines whose vertex shader takes stage-in attributes, as before";
    REMIRROR: Bool = "on", Gpu, KillSwitch, Number,
        "0: a texture made again isn't shown again by entries showing it; buffers|ranges(-verify): see native/buffer_epoch.rs";
    COMPUTE_WAIT_S: Int = "120 on iOS, else off", Gpu, Experimental, Value,
        "Seconds a compute pipeline may hold its frame to be made, so its dispatch is not dropped; 0 = the frame's budget";
    DRAW_WAIT_S: Int = "10", Gpu, Experimental, Value,
        "Seconds a frame may hold for its draws' new pipelines before the rest are put off and their draws dropped; 1 to 120";
    COMPUTE_WARM: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: on iOS, compute pipelines earlier runs bound are no longer made in the background at boot";
    COMPILE_THREADS: Int = "3 on iOS, else the performance cores but two", Metal, Experimental, Value,
        "Threads that make new pipelines, 1 to 8; each compile runs in Metal's compiler service";
    COMPUTE_COMPILE_OFFLOCK: Bool = "off", Gpu, Experimental, OnlyOne,
        "1: a cold compute pipeline's Metal compile wait (the BVH builder's too) runs with the title and list locks released (#1)";
    RENDER_COMPILE_OFFLOCK: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: a cold vertex/pixel pipeline's shader translation and Metal compile wait run under the title lock again";
    RESOURCE_REGISTRY: Enum = "off", Gpu, Experimental, Value,
        "1 checks live resources in a sharded registry instead of safe_read; verify compares (#1, expires 2026-12-17)";
    RTV_VIEWS: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: disables layered and same-family color attachment views (#528, expires 7 days after merge)";
    SAMPLER_REDUCTION: Bool = "off", Gpu, Experimental, OnlyOne,
        "1: Apple10+ min/max reduction for fully linear dynamic samplers (#528, expires 14 days after merge)";
    SAMPLE_MASK: Bool = "off", Gpu, Experimental, Number,
        "Applies the console's quad sample mask to Metal fragment shaders (audit tracker #528; review by 2026-12-15)";
    SHADER_MESH_INDEX_BOUNDS: Bool = "off", Gpu, Experimental, Number,
        "1: a mesh shader culls a primitive with a corner past its vertices; every mesh library changes (convert them first)";
    SHADER_PARTICLE_LOCAL_WAVES: Bool = "off", Gpu, Experimental, Number,
        "Uses each Metal SIMD group to reduce its own lights for the particle light atlas (#12; review by 2026-12-15)";
    SHADER_SHADOW_OCCLUSION: Bool = "off", Gpu, Experimental, Number,
        "Uses a synthetic occluder for shadow rays when the BVH builder is off (#54; review by 2026-12-15)";
    SCAN_TARGETS: Bool = "off", Gpu, Experimental, SetNotEmptyNotZero,
        "The texture scanner also reads render targets, as it did before";
    SKIP_DRAWS: List = "unset", Gpu, Diagnostic, Value,
        "Comma list of 16-digit shader hashes; drops every draw whose pipeline uses one; other entries are ignored";
    SKIP_DRAWS_ALTERNATE: Bool = "off", Gpu, Diagnostic, Set,
        "Drops the SKIP_DRAWS draws only in frames after an even number of presents", requires SKIP_DRAWS;
    SKIP_GROUPS: List = "unset", Gpu, Experimental, Value,
        "<name>:[off,][count,][<n>/<of>,]<hash>,..;..: groups left out, or run <n> of <of> frames; off = later; count = counted";
    SKIP_PIPELINES: List = "unset", Gpu, Diagnostic, Value,
        "Comma list of 16-digit shader hashes; drops every draw and dispatch of a pipeline that uses one";
    SMOOTH: String = "off", Gpu, Experimental, Value,
        "<rate>[:<behind>[:turn|watch]], as 30: pictures between the title's own; turn: led by the stick (expires 2027-01-06)";
    SMOOTH_TURNS: Int = "15", Gpu, Experimental, Value,
        "SMOOTH's rules for fast turns, a sum: 1 distance there, 2 by camera, 4 cut by stick, 8 even pace (expires 2027-01-07)", requires SMOOTH;
    SUBMIT_AHEAD: Enum = "off", Gpu, Experimental, Value,
        "1: a helper thread scans queued submissions before the submit thread gets there (#127); verify: both scan";
    SUBMIT_THREAD: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "Submissions, queue signals and waits, presents on a \"baremetal submit\" thread; fold: a Signal joins the work's buffer";
    SPAN_PRUNE: Bool = "off", Gpu, Experimental, OnlyOne,
        "1: retires idle unreferenced span buffers beyond 64 (#8, expires 2026-12-16)";
    SUBMIT_TIMING: Bool = "off", Gpu, Diagnostic, Set,
        "Logs each submission's CPU time, split into prep and encode+commit";
    SYNC_PROBES_OFFLOCK: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: texture probe reads run under the title lock again instead of off the lock";
    TILE_COPIES: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "A ground or shore tile the title copies once is whole and up to date before that copy; 0: as any other texture";
    TABLE_TEXTURE_INDICES: Bool = "on", Gpu, KillSwitch, Number,
        "Before draws, prepare texture indices proven to come from raw table SRVs at a draw-constant offset", requires BAKE_SOURCES;
    TABLE_TEXTURE_INDICES_FROM_VIEWS: Bool = "off", Gpu, Experimental, Number,
        "1 also prepares texture indices at raw table SRV offsets read from another raw table view (#230, expires 2026-12-16)", requires TABLE_TEXTURE_INDICES;
    TABLE_CLEAN: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: disables the check that skips re-reading descriptor tables found clean within one submission";
    TABLE_CLEAN_RANGES: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: a descriptor table that overlaps entries already found clean in a submission is read whole again";
    TEXTURE_BACK: Enum = "water", Gpu, Experimental, Value,
        "Copies GPU-written UAV textures back to title memory: 1 or water: four water map shapes; all: every one";
    TEXTURE_DROP_TOP_MIP: Enum = "unset", Gpu, Experimental, Value,
        "1 drops mip 0 (side >= 1024), 2 mip 1 too (>= 4096), 3 data maps to 256; ,retained reads kept mips (review 2027-01-05)";
    TEXTURE_FILL_COPIED: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "With TEXTURE_FILL_FIRST, a texture given all its levels for a GPU copy is filled before entries show it; 0: after";
    TEXTURE_FILL_FIRST: Bool = "off", Gpu, Experimental, OnlyOne,
        "1: a texture made again with other levels is filled before entries show it; zeros of unmapped pages never replace one";
    TEXTURE_HELPERS: Bool = "off", Gpu, Experimental, Number,
        "Reuse texture read workers for upload batches and large probe rounds (#705, review by 2026-12-15)";
    TEXTURE_KEEP_PLACED_SRV: Bool = "off", Gpu, Experimental, OnlyOne,
        "Keeps a compatible placed texture SRV until its evicted replacement is ready (#627)";
    TEXTURE_MARKS: Bool = "off", Gpu, Experimental, OnlyOne,
        "1: writes, mappings and placements the host hears of say which textures are read again, before work names them";
    TEXTURE_PATIENCE: Bool = "off", Gpu, Experimental, OnlyOne,
        "1: the budget shrinks shown textures after 5 s unnamed; its last resort waits 15 of 20 s past the ceiling and is undone";
    TEXTURE_RECORDS: Bool = "on", Gpu, Experimental, UnlessZero,
        "Before draws, prepares the textures of a table's records a pixel picks from (layers of the ground); 0 does not", requires TEXTURE_WORDS;
    TEXTURE_REFUSED_WAIT: Int = "512", Gpu, Experimental, Value,
        "Submissions a texture that lost pages waits at most between reads that are refused (with TEXTURE_MARKS); 0: none";
    TEXTURE_SCAN_MBPS: Int = "300", Gpu, Experimental, Value,
        "MiB per second the texture scanner may read; empty means 300; 0 or a non-number means no limit";
    TEXTURE_SUBRESOURCE_SYNC: Bool = "off", Gpu, Experimental, OnlyOne,
        "1 hashes, uploads and copies back texture memory by mip and array slice, only the changed ones (#14, expires 2026-12-17)";
    TEXTURE_SWAP_WAIT: Bool = "off", Gpu, Experimental, OnlyOne,
        "1: entries take a texture made again once the work in flight cannot meet it, and it is resident by then";
    TEXTURE_TOPS_WHEN_NAMED: Bool = "off", Gpu, Experimental, Number,
        "A texture made without its finest mips gets them once work names it, not when the title maps them (loading)";
    TEXTURE_TRIMMED_LOD: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: keeps the original LOD clamp after trimming mips from a sampled texture (#528, expires 7 days after merge)";
    TEXTURE_WORDS: Bool = "on", Gpu, Experimental, UnlessZero,
        "Before draws, prepares textures named through a chain of buffers (skin, clothes, layered things); 0 leaves them black", requires TABLE_TEXTURE_INDICES;
    TEXTURE_WRITE_WATCH: String = "off", Gpu, Experimental, Value,
        "1 tracks completed writes and uploads dirty rows. check reports event and probe overlap (#128, expires 2026-12-15)";
    TIMER_COALESCE_PUMP: Bool = "off", Gpu, Experimental, OnlyOne,
        "Coalesces empty pumps and defers one periodic refresh to a submit (#23, expires 14 days after merge)";
    TIMER_COMPLETION_WAKE: Bool = "off", Gpu, Experimental, OnlyOne,
        "Wakes the host progress thread on Metal completion and polls less often for fences alone (#627)";
    TIMER_IDLE: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: the 1 ms host timer refreshes on every tick even when nothing is pending";
    TIMER_NONBLOCK: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: the 1 ms timer tick blocks on the title lock again instead of leaving the refresh to the lock holder";
    TRACE_BIND: Bool = "off", Gpu, Diagnostic, Set,
        "Logs pipeline binds: each pipeline's first bind, bind counts, and console pipeline state at its draw";
    TRACE_BLACK: String = "off", Gpu, Diagnostic, Value,
        "1 or <us a picture>[,<names file>]: names the material textures that can only be black or wrong, and why";
    TRACE_BVH_COPIES: Bool = "off", Gpu, Diagnostic, Number,
        "Logs each ray-tracing structure copy and reported size of the BVH builder, and copies that overlap a structure", requires BVH_BUILDER;
    TRACE_CLOTH: List = "unset", Gpu, Diagnostic, Value,
        "all, or mesh shader hashes: a line when a cloth draw's rows, table (and its texels) or material textures change";
    TRACE_CONTENT: String = "unset", Gpu, Diagnostic, Value,
        "<dir>[,<seconds>[,<format>]]: dumps content draws' tables and textures, from that second, one format only";
    TRACE_CREATE: Int = "off", Gpu, Diagnostic, Value,
        "Logs each texture the title creates that is this wide or high or more, with the title functions that asked";
    TRACE_DESCRIPTORS: Enum = "unset", Gpu, Diagnostic, Value,
        "Logs the descriptor table entries the host mirrors again; sites also logs the title's store sites";
    TRACE_DISPATCH_FLAGS: Bool = "off", Gpu, Diagnostic, Set,
        "Logs the first dispatch with each flags value and its unknown bits, and the first type-105 indirect one";
    TRACE_DISPATCH_INPUT: String = "unset", Gpu, Diagnostic, Value,
        "<hash>:<table>.<entry>:<constants>.<dword>:<bytes>: logs whether that dispatch's input changed before its buffer ended", requires TRACE_GPU_FAILS;
    TRACE_DRAW_INPUTS: List = "unset", Gpu, Diagnostic, Value,
        "Comma list of shader hashes: once in 64 frames, what the GPU has for their draws, against title memory";
    TRACE_FLOW: List = "unset", Gpu, Diagnostic, Value,
        "<seconds>[,<frames>]: after that many seconds, captures the draw flow for that many presents (2)";
    TRACE_FLOW_DRAWS: Bool = "off", Gpu, Diagnostic, Set,
        "Adds a \"flow: draw\" line for every draw into HDR targets during the flow capture", requires TRACE_FLOW;
    TRACE_FLOW_DUMP: List = "unset", Gpu, Diagnostic, Value,
        "Comma list of shader hash suffixes; logs the words of the small buffers those shaders name", requires TRACE_FLOW;
    TRACE_FLOW_IMAGES: String = "unset", Gpu, Diagnostic, Value,
        "Existing folder: writes slice 0 of each texture the late flow statistics read, as a PPM image", requires TRACE_FLOW;
    TRACE_FLOW_SNAP: List = "unset", Gpu, Diagnostic, Value,
        "Comma list of shader hash suffixes; GPU-copies targets after chosen draws and UAVs around dispatches", requires TRACE_FLOW;
    TRACE_FLOW_SNAP_AT: List = "1,30,60,90,120", Gpu, Diagnostic, Value,
        "Comma list of draw numbers to snapshot (at most 16, above 0); empty or invalid uses 1,30,60,90,120", requires TRACE_FLOW_SNAP;
    TRACE_FLOW_TEXTURES: List = "unset", Gpu, Diagnostic, Value,
        "Comma list of compute shader hash suffixes; adds the textures they name to the late flow texture lines", requires TRACE_FLOW;
    TRACE_FLOW_WHEN: String = "unset", Gpu, Diagnostic, Value,
        "File path: the flow capture also waits until that file exists, then removes it", requires TRACE_FLOW;
    TRACE_FORMATS: Bool = "off", Gpu, Diagnostic, SetNotZero,
        "Logs each DXGI format the title uses that the native host does not map, once, with use counts";
    TRACE_FREED: Bool = "off", Gpu, Diagnostic, SetNotZero,
        "Logs host and GPU uses of title memory that the title's allocator has freed";
    TRACE_GROUND: Bool = "off", Gpu, Diagnostic, SetNotZero,
        "Names layers of the ground that were missing or old when its pages were composed, before and after the scan";
    TRACE_HEAP_DRAWS: List = "unset", Gpu, Diagnostic, Value,
        "Comma list of shader hashes, plus all, +all or 1 for a 15-frame scan summary; logs bindless heap state";
    TRACE_HEAP_SET: Int = "unset", Gpu, Diagnostic, Value,
        "Frames: every 64 frames reports heap residency, including entries no bound table named for that long";
    TRACE_HOLD: Bool = "off", Gpu, Diagnostic, Set,
        "Logs each queue head when it is first found held and when it goes on";
    TRACE_UAV_TARGETS: List = "unset", Gpu, Diagnostic, Value,
        "16-digit shader hashes: each table entry their draws and dispatches use, what it shows and if pending";
    STALE_VIEWS: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: a buffer-only dispatch's table entry the mirror put off keeps its earlier view, as before";
    STALE_VIEWS_MIXED: Bool = "off", Gpu, Experimental, Number,
        "A compute stage that also reads textures gets the null view for put-off store entries too (else each is logged)";
    STALE_VIEWS_DRAWS: Bool = "off", Gpu, Experimental, Number,
        "A draw gets the null view for put-off store entries too, as compute does (else each one kept is logged)";
    TRACE_HELD_WRITES: Bool = "off", Gpu, Diagnostic, Set,
        "Once a queue head is held on a value for 3 s: where the writes it waits for are, and the held backlogs";
    TRACE_IC: Int = "unset", Gpu, Diagnostic, Value,
        "Traces the irradiance cache verify pass one frame in N; empty or 0 is off; a non-number means 16";
    TRACE_KIT: Bool = "off", Gpu, Diagnostic, Set,
        "Logs each console kit feature the title uses that the host does not handle";
    TRACE_MEMORY: Int = "unset", Gpu, Diagnostic, Value,
        "Seconds between memory-by-kind log lines; each stops the game for about a second; 0 or a non-number is off";
    TRACE_MESH_COUNTS: Bool = "off", Gpu, Diagnostic, Set,
        "Logs mesh dispatch group counts and count-buffer values read from title memory, with a tally";
    TRACE_MISSING: Int = "unset", Gpu, Diagnostic, Value,
        "Logs the first calls of unimplemented object methods; value: bytes shown behind argument 3 (0x40)";
    TRACE_MISSING_CALLS: Int = "12", Gpu, Diagnostic, Value,
        "Calls logged per unimplemented method slot; a non-number means 12", requires TRACE_MISSING;
    TRACE_PASSES: List = "unset", Gpu, Diagnostic, Value,
        "<dir>,<skip>,<presents>: after skip world presents (100), traces N presents' passes (4) into dir (.)";
    TRACE_PASSES_DUMP_EACH: Bool = "off", Gpu, Diagnostic, Set,
        "Dumps the pass trace's named textures at every present of the window, not only at its last", requires TRACE_PASSES;
    TRACE_PASSES_EVERY: Int = "unset", Gpu, Diagnostic, Value,
        "Seconds between pass-trace windows, the first after <skip>; a non-number means no timer", requires TRACE_PASSES;
    TRACE_PASSES_KEY: Bool = "off", Gpu, Diagnostic, Number,
        "F9 in the game window opens the pass trace window; trace entries mark stale GPU mirrors", requires TRACE_PASSES;
    TRACE_PASSES_WHEN: String = "unset", Gpu, Diagnostic, Value,
        "Trigger file path: a pass-trace window opens when the file exists; each window deletes it", requires TRACE_PASSES;
    TRACE_PIPELINE_SKIPS: List = "unset", Gpu, Diagnostic, Value,
        "<first present>,<count>: logs pipeline skips per present in that window; bad values warn and stay off";
    TRACE_PIPES: Bool = "off", Gpu, Diagnostic, Set,
        "Logs each guessed render pipeline's depth, stencil and blend state, rect_strip and page_table";
    TRACE_PRESENT: Int = "unset", Gpu, Diagnostic, Value,
        "Logs draws into presented textures: the first, then every <n>th (0 acts as 1), at most 12";
    TRACE_RECORDS: List = "unset", Gpu, Diagnostic, Value,
        "Logs indirect dispatch records as the GPU reads them: 1 for every compute program, or a list of hashes";
    TRACE_RECORD_WRITERS: List = "unset", Gpu, Diagnostic, Value,
        "Logs zero mesh records and their candidate writers; a value of 16+ chars names compute hashes instead";
    TRACE_RECTS: Bool = "off", Gpu, Diagnostic, Set,
        "Logs the first 3 rect-list draws per pipeline with vertices, and the first 16 dropped indexed rect lists";
    TRACE_ROOT_MEMORY: List = "unset", Gpu, Diagnostic, Value,
        "16-hex shader hashes: logs root memory and arguments of the first 400 matching draws and direct dispatches (#745)";
    TRACE_ROOT_SIGNATURES: Bool = "off", Gpu, Diagnostic, SetNotEmptyNotZero,
        "Logs each distinct root signature the title creates, once, with every parameter and table range";
    TRACE_ROOT_SPAN: Int = "unset", Gpu, Diagnostic, Value,
        "Bytes: logs root views whose title range stops being linear in its pool within that span (default 1 MiB)";
    TRACE_SHADER_CACHE: Bool = "off", Gpu, Diagnostic, SetNotEmptyNotZero,
        "Adds a shader and Metal library cache hit and miss line to each 64-frame log";
    TRACE_SILENT: Bool = "off", Gpu, Diagnostic, Number,
        "Counts the places the host gives the GPU zeros instead of what the title asked, logged every 2 s";
    TRACE_STALE: Int = "unset", Gpu, Diagnostic, Value,
        "Every <seconds> (5 if not a positive number) checks that heap entries match title memory";
    TRACE_SPLIT_DRAWS: List = "unset", Gpu, Diagnostic, Value,
        "16-digit shader hashes, or mesh: each such draw runs in a numbered render pass of its own, so a GPU fault names it", requires TRACE_GPU_FAILS;
    TRACE_STREAM: Bool = "off", Gpu, Diagnostic, Set,
        "Logs each distinct pipeline state stream subobject sequence, with the first full stream";
    TRACE_TARGETS: Bool = "off", Gpu, Diagnostic, Set,
        "Logs per present the textures drawn, cleared and presented, dropped work, and first draws' root data";
    TRACE_TEXTURE_SYNC: Bool = "off", Gpu, Diagnostic, Set,
        "Logs texture sync cost (probes, uploads, hot textures) once a second, and address takeovers";
    TRACE_TITLE_LOCK: Bool = "off", Gpu, Diagnostic, Set,
        "Logs once a second how long the title lock was held and waited for, by call site";
    TRACE_TWIN: Bool = "off", Gpu, Diagnostic, Set,
        "Logs each twin copy and the kind of command it precedes";
    TRACE_UNMAPPED_LEVELS: Bool = "off", Gpu, Diagnostic, Set,
        "Every 64 submissions logs the bytes of texture mip levels whose title pages are all unmapped";
    TRACE_WARM_FAILS: Bool = "off", Gpu, Diagnostic, Number,
        "Logs the name and Metal error of each compute pipeline that fails in the warm-up before the title";
    TRACE_WATCH: Bool = "off", Gpu, Diagnostic, Set,
        "Logs watch-dirty uploads of 853x480 format-26 textures and a periodic upload count summary";
    TRACE_VIEW_HOLES: Bool = "off", Gpu, Diagnostic, Number,
        "Every 10 s, one line: views with a hole, pages reached by address without a view, and how many stayed so for 10 s";
    TRACE_WRITES: Bool = "off", Gpu, Diagnostic, Set,
        "Warns on every list value write, memory-value wait and ExecuteCommandLists submission";
    TRACE_XMEM_PROTECT: Bool = "off", Gpu, Diagnostic, SetNotEmptyNotZero,
        "Logs XMemVirtualAlloc protections and, every 10 s, range counts by protection";
    TWIN_FAST: Enum = "off", Gpu, Experimental, Value,
        "1 caches depth-twin texture lookups and scans only bound slots; verify compares (#1, expires 2026-12-17)";
    UNMAPPED_VIEWS_ALL: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "Null buffer views past the 4,096 tried again wait for their first page; 0: null until all pages are mapped";
    UAV_CLEAR_REGIONS: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: restore whole-level slice-zero UAV clears for render targets only (#528, expires 7 days after merge)";
    UAV_DECLARED_ONLY: Bool = "off", Gpu, Experimental, Number,
        "A dispatch marks GPU-written only the table entries its shader declares, not at least 16";
    UNORDERED_NOW_KB: Int = "1024", Gpu, Experimental, Value,
        "KiB of UAV-only textures made from view-heap records at heap creation, 1024 = 1 MiB (from foxhound, #230, exp. 12-16)";
    VIEW_TABLE: Enum = "open", Gpu, Diagnostic, Value,
        "How the view table is shared: open = without a lock; lock = one lock per use; check = lock until this device tested it";
    VIEWS_RECLAIM: Bool = "off", Gpu, Experimental, SetNotZero,
        "Frees memory/constant views no view heap names; measure: counts them, frees none (#53, expires 14 days after merge)";
    VOLUME_UAV_RANGE: Bool = "off", Gpu, Experimental, OnlyOne,
        "1: bounds Texture3D UAV access to the descriptor W range (#528, expires 14 days after merge)";
    WRITTEN_BEFORE_SYNC: Bool = "off", Gpu, Experimental, Number,
        "Textures earlier dispatches wrote stop taking title memory before the next sync, not after it";

    // Metal
    AB_SCHEDULE: String = "unset", Metal, Diagnostic, Value,
        "Alternates live performance switches at presents and traces each phase: SWITCH=0;60s or @file";
    COMPUTE_BATCH_GATES: Bool = "on", Metal, KillSwitch, UnlessZero,
        "0 gates indirect compute dispatches one by one instead of one batched gate dispatch per wave";
    COMPUTE_BUFFER_BARRIERS: Bool = "on", Metal, Stable, UnlessZero,
        "0 disables synthetic compute boundaries for overlapping buffer accesses (#526)", requires CONCURRENT_COMPUTE;
    COMPUTE_DEP_BARRIERS: Enum = "off", Metal, Experimental, Value,
        "1 elides independent compute barriers. verify counts candidates (#681, expires 14 days after merge)";
    COMPUTE_EXACT_HAZARDS: Enum = "off", Metal, Experimental, Value,
        "1 skips proven redundant synthetic barriers. verify counts skips (#681, expires 14 days after merge)", requires COMPUTE_BUFFER_BARRIERS;
    COMPUTE_NARROW_BARRIERS: Enum = "off", Metal, Experimental, Value,
        "1 narrows barriers in buffer-only compute passes. verify counts candidates (#681, expires 14 days after merge)";
    GPU_CLOCK: Enum = "off", Metal, Experimental, Value,
        "low or mid: asks the driver once for a lower graphics clock; a private call iOS may refuse, off: its own choice";
    LIST_BOUNDARY_FREE: Bool = "off", Metal, Experimental, OnlyOne,
        "1: no implicit full barrier between command lists of one submit; the title's own barriers still order (#681)";
    COMPUTE_HAZARD_SAME_PIPE_FREE: Bool = "on", Metal, KillSwitch, UnlessZero,
        "1: no buffer-hazard barrier between back-to-back dispatches of one pipeline; picture bisection aid for #329 (#681)";
    HAZARD_NEAR: Enum = "1", Metal, Experimental, Value,
        "1: compute hazards keep where pool ranges lie until a buffer comes or goes; verify: asks the tree too; 0: tree only";
    CONCURRENT_COMPUTE: Bool = "on", Metal, KillSwitch, UnlessZero,
        "0 opens Metal compute encoders as serial instead of concurrent";
    COUNT_GREEN: Bool = "off", Metal, Diagnostic, Set,
        "Probes nine pixels per presented frame, counts blank-movie green frames, logs present pacing each second";
    DEBUG_MESH_DEPTH_ONLY: Bool = "off", Metal, Diagnostic, Set,
        "Refuses mesh pipelines that have a pixel stage, so only depth-only mesh passes draw";
    DUMP_MESH_PAIRS: String = "unset", Metal, Diagnostic, Value,
        "Directory for converted libraries and descriptors of mesh pipelines with a pixel stage, by outcome";
    FENCE_ON_BARRIER: Bool = "off", Metal, Experimental, OnlyOne,
        "Chains passes with two-wave fence lists so compute and render passes with no barrier between them overlap";
    FRAME_OVERLAP: Bool = "off", Metal, Experimental, OnlyOne,
        "Commit half of a 16+ pass submission before encoding the rest (#23, expires 2026-12-16)";
    METAL_REQUEST_RESIDENCY: Bool = "off", Metal, Experimental, Number,
        "Each heap's residency set calls requestResidency after each commit instead of being made resident again";
    METAL_RESIDENCY_SETS: Enum = "auto", Metal, Experimental, Value,
        "0: per encoder; heap[:cap[:floor]] MiB: sets; pool[:cap[:floor]]: +pools on queues; pool-relief: idle go at pressure";
    MSC_DYLIB: String = "/usr/local/lib/libmetalirconverter.dylib", Metal, Stable, Value,
        "Path to the Metal Shader Converter library; unset or empty uses the installed default";
    MSC_TARGET: Enum = "off", Metal, Experimental, Value,
        "1: shader converter targets this macOS and GPU family. check compares each conversion (#745, expires 2026-12-15)";
    MSC_UNALIGNED_TYPED: Bool = "on", Metal, KillSwitch, UnlessZero,
        "0 converts typed-buffer modules without the unaligned-typed-buffer converter option (pre-27-November path)";
    NO_PIPELINE_ARCHIVE: Bool = "off", Metal, KillSwitch, Number,
        "Turns off the on-disk Metal binary pipeline archive; the plain library cache still works";
    ORDER_FILLS: Bool = "on", Metal, KillSwitch, UnlessZero,
        "On a queue without residency sets, the title's value writes wait for the queue's earlier work, as on the console";
    QUEUE_DONE_WAITS: Bool = "off", Metal, Experimental, Number,
        "Without residency sets, a command buffer waits on the GPU for the one before it before its signals and value writes";
    GPU_STALL_S: Int = "45", Metal, Experimental, Value,
        "Seconds with nothing finished and a command buffer that long in flight before the GPU counts as stopped; 0: never";
    COMPUTE_READY_MOST: Int = "0", Metal, Experimental, Value,
        "Compute pipelines made at boot that wait for their use while the app has 1 GiB left; 0: 768, fewer when room is short";
    RENDER_RECORD: Bool = "on", Metal, KillSwitch, UnlessZero,
        "0: render and mesh pipeline descriptions are no longer recorded for the warm-up at boot";
    RENDER_WARM: Int = "0", Metal, Experimental, Value,
        "Threads, 0 to 4, that make the render and mesh pipelines earlier runs recorded, from the first render pipeline on";
    RENDER_WARM_ONCE: Bool = "off", Metal, Experimental, Number,
        "1: with RENDER_WARM_USED, recorded pipelines no run asked for are made once, for the archive, and let go of";
    RENDER_WARM_USED: Int = "0", Metal, Experimental, Value,
        "RENDER_WARM makes only what this many of the last runs asked for (0: all; up to 8)";
    RECOVER_LOST_S: Int = "30", Metal, Experimental, Value,
        "Seconds a command buffer may go unreported before its signals and writes are paid on the CPU; 0: never";
    ORDER_ENCODERS: Bool = "off", Metal, Experimental, Number,
        "1: a command buffer's encoders are chained by fences; 2: across buffers too, and a set's queue waits on no event";
    PASSES_PER_BUFFER: Int = "0", Metal, Experimental, Value,
        "Most passes of a submission per command buffer; 0 puts the whole submission in one; bad values give 0";
    PASS_SPANS: Bool = "off", Metal, Diagnostic, Number,
        "With BAREMETAL_PASS_TIMING: each pass's start and end on the GPU goes to pass-spans.txt, 128 MiB at most";
    PASS_TIMING: Bool = "off", Metal, Diagnostic, SetNotEmptyNotZero,
        "Samples GPU timestamps per pass and logs the slowest passes and programs about every 10 seconds";
    REQUIRE_GPU: Bool = "off", Metal, Diagnostic, SetNotEmptyNotZero,
        "Tests only: a GPU or Metal test that would skip (no Metal device or converter) fails instead";
    TEXBUF_KEPT: Int = "65536", Metal, Experimental, Value,
        "Textures of typed buffer views kept over all buffers; past it one goes for each made, the longest unasked first";
    TEXBUF_WINDOW: Bool = "off", Metal, Experimental, Number,
        "Read-only typed views of a 256-element window share a texture (#23; expires 14 days after merge, bench verdict in #23)";
    TEXTURE_COMPRESS: Enum = "off", Metal, Experimental, Value,
        "1: depth textures drop usages that stop lossless compression; 2: typed colour targets too; 3: also those shaders write";
    TRACE_ARCHIVE: Bool = "off", Metal, Diagnostic, Number,
        "Logs one line per pipeline archive writer round with what was added and what is left";
    TRACE_COMMITS: Bool = "off", Metal, Diagnostic, Number,
        "Logs each command buffer when committed (encoders, pipelines, counts) and when it completes";
    TRACE_FRAME_TIME: Bool = "off", Metal, Diagnostic, Number,
        "Logs a per-frame host time breakdown, plus load, DirectStorage and peak footprint totals once; 2 also splits GPU idle";
    TRACE_GATE: Bool = "off", Metal, Diagnostic, Number,
        "Records the largest dispatch record each gate let run or stopped and logs it once a second";
    TRACE_GPU_FAILS: Enum = "unset", Metal, Diagnostic, Value,
        "Any value labels command buffers and reports GPU failures; names: no encoder status; counts: also empty indirect work";
    TRACE_GPU_WRITES_SPAN: String = "unset", Metal, Diagnostic, Value,
        "GPU stores that can reach title memory: 1 = the general heap block; or <start>:<len>[:<lines>] in hex; first 512 lines";
    TRACE_INDIRECT_GPU: List = "unset", Metal, Diagnostic, Value,
        "Logs indirect dispatch group counts as the GPU left them; comma/space list of 8-16 hex hashes, 1 means all";
    TRACE_RESIDENCY: Bool = "off", Metal, Diagnostic, Number,
        "Times residency-set calls and commits; logs calls over 50 ms and a summary once a second";
    TRACE_VALUE_WRITES: Enum = "unset", Metal, Diagnostic, Value,
        "1: logs value writes into the range the system layer watches, and fence signals paid on the CPU; all: every write";
    WIRE_READY: Bool = "on on iOS, else off", Metal, Experimental, Value,
        "0: title pages not in memory are left for the driver to read in as it wires a buffer (a start froze the phone so)";

    // Shader
    DEBUG_MISSING: Bool = "off", Shader, Diagnostic, Set,
        "Prints each instruction that reads a missing value while translating";
    DEBUG_PS: Enum = "unset", Shader, Diagnostic, Value,
        "Pixel float exports write a debug colour: white, id (program hash colour), alpha, or in<N> (raw input N)";
    DEBUG_PS_RED: Bool = "off", Shader, Diagnostic, Set,
        "Every translated pixel shader writes red";
    DEBUG_VS_PARAM: List = "unset", Shader, Diagnostic, Value,
        "Vertex shaders write 1.0 to every channel of the listed parameter rows; comma list of row numbers";
    DEBUG_VS_POS: Bool = "off", Shader, Diagnostic, Set,
        "Vertex positions come from the raw vertex xy scaled by 1/32768";
    DEBUG_VS_TRI: Bool = "off", Shader, Diagnostic, Set,
        "Every vertex shader draws a full-target triangle from the vertex id";
    DXIL: String = "unset", Shader, Deprecated, Value,
        "Path to dxil.dll for the DXIL validator; default is the newest Windows Kits copy (Windows host only)";
    EXPORT_INTERLEAVED: Bool = "off", Shader, Diagnostic, Set,
        "Emits each pixel export store right after its value (the old order) to compare pictures";
    GUESS_VERTEX_CONSTANT_TAIL: Bool = "on", Shader, KillSwitch, Number,
        "Extends a guessed vertex shader's trailing root constants through consecutive scalar inputs";
    LDS_BOUNDS: Bool = "off", Shader, Experimental, Number,
        "Bounds-checks shader LDS accesses (audit tracker #528; review by 2026-12-15)";
    LDS_FIRST_INIT: Bool = "on", Shader, KillSwitch, UnlessZero,
        "Lets thread zero initialize LDS even when EXEC masks it out (ported from foxhound, #22, expires 2026-12-16)";
    SHADER_WIDE_LOOP_EXITS: Bool = "on", Shader, KillSwitch, UnlessZero,
        "Retries split-wave compute loops with host-wave-uniform exits (ported from foxhound, #22, expires 2026-12-16)";
    SHADER_WATER_TILE_LIGHTING: Bool = "on", Shader, KillSwitch, UnlessZero,
        "Rewrites water tile allocation and lighting writers on wave32 hosts (ported from foxhound, #22, expires 2026-12-16)";
    NO_CONSOLE_FLOW: Bool = "off", Shader, KillSwitch, Number,
        "Uses the upstream lowering alone, never the console-flow lowering; part of the shader cache key";
    NO_ORDERED_ATOMICS: Bool = "off", Shader, KillSwitch, Number,
        "Pixel 64-bit image atomics at the own texel use the lock path instead of rasterizer-ordered views";
    PROVE_DESCRIPTOR_RELAYS: Bool = "on", Shader, KillSwitch, Number,
        "Carries a lockstep branch's mask proof through single-entry jumps when a descriptor dword has no host value";
    PROVE_MESH_SPILL_COPIES: Bool = "on", Shader, KillSwitch, Number,
        "Retries an unmade Wave64 mesh mask join after proving its spill arms copied one scalar dword (#11, remove 2026-12-08)";
    SHADER_LOOP_LIMIT: Int = "16384", Shader, Diagnostic, Value,
        "Iterations per entry before a translated loop stops and kills the lane; decimal or 0x hex; 0 or bad = 16384";
    SHADER_GEOMETRY_LOOP_LIMIT: Int = "unset", Shader, Experimental, Value,
        "Turns before a vertex or mesh program's loop stops, if below SHADER_LOOP_LIMIT: caps draws whose loop counts are wrong";
    SHADER_OPT: Int = "1024", Shader, Experimental, Value,
        "64 raw loads, 128 quad swaps, 512 LDS wave lockstep first, 1024 declared early depth (#23, #627, #745, review 12-15)";
    SHADER_HEAP_KIND_GUARD: Bool = "off", Shader, Experimental, Number,
        "1: a texture at a heap slot a shader computes is read only where the slot holds one, else zeros (needs a prebake)";
    SHADER_MESH_COUNTS: Bool = "off", Shader, Experimental, Number,
        "1: a mesh shader sets its own output counts and reads uniform first lanes with no exchange (needs a prebake)";
    STALE_JOINS: Bool = "off", Shader, Experimental, Number,
        "Treats a join of an unknown descriptor dword with data or a mask as two variables sharing a register";
    TRACE_CONSOLE_FLOW: Bool = "off", Shader, Diagnostic, Set,
        "Prints one stderr line per program lowered with console flow and why, plus flow details";
    WARP: Bool = "off", Shader, Deprecated, Number,
        "Uses the D3D12 WARP software adapter instead of hardware (Windows host only)";

    // Diag
    BCPACK_CASES: String = "unset", Diag, Diagnostic, Value,
        "Test input: folder of packed BCn chunks with reference outputs for the ignored bcpack reference test";
    BCPACK_TABLES: String = "unset", Diag, Diagnostic, Value,
        "Test input: the format table file for the ignored bcpack reference test";
    CODE: String = "unset", Diag, Diagnostic, Value,
        "Tool input: path of a dumped code piece for the guess example";
    CONSOLE_DXC: String = "unset", Diag, Diagnostic, Value,
        "Test input: path to the console dxc; differential translation tests skip without it";
    CONTAINER: String = "unset", Diag, Diagnostic, Value,
        "Tool input: path of a shader container for the disasm and guess examples";
    DIFF_ONLY: String = "unset", Diag, Diagnostic, Value,
        "Test input: name of the one differential test case to run; unset runs all";
    DUMP_DXIL: String = "unset", Diag, Diagnostic, Value,
        "Test input: folder where wave32 tests write their DXIL containers for the Metal converter";
    DXC_DYLIB: String = "unset", Diag, Diagnostic, Value,
        "Tool input: path to libdxcompiler.dylib for the Metal demo and the --dxc tool; panics if unset";
    EXIT_CHILD: Bool = "off", Diag, Diagnostic, Set,
        "Test input: marks the child process of the thread-exit test, which then ends the other threads";
    IMPORTS: String = "unset", Diag, Diagnostic, Value,
        "Test input: path of a --list-imports dry run; checks that every served import has a signature";
    META: String = "unset", Diag, Diagnostic, Value,
        "Tool input: path of a dumped metadata piece for the guess example";
    PC_DXC: String = "unset", Diag, Diagnostic, Value,
        "Test input: path to the PC dxc.exe; default is dxc.exe next to dxil.dll";
    PIECE: String = "unset", Diag, Diagnostic, Value,
        "Tool input: path of a dumped code piece for the disasm example";
    PS: String = "unset", Diag, Diagnostic, Value,
        "Tool input: path of a pixel shader container for the pair example";
    REAL_VCRT: String = "unset", Diag, Diagnostic, Value,
        "Test input: path to the title's vcruntime140.dll for the real C++ exception test; skipped if unset";
    RECT: Bool = "off", Diag, Diagnostic, Set,
        "Tool input: the guess example translates with rectangle lists on";
    REF_PS: String = "unset", Diag, Diagnostic, Value,
        "Test input: path of a reference pixel shader DXIL that replaces the test's own";
    REF_VS: String = "unset", Diag, Diagnostic, Value,
        "Test input: path of a reference vertex shader DXIL; default is a stub vertex shader";
    SAVE_CHILD: String = "unset", Diag, Diagnostic, Value,
        "Test input: save root folder for the save crash-test child process";
    SAVE_OP: Enum = "unset", Diag, Diagnostic, Value,
        "Test input: crash-test child operation; update runs an update, any other value a delete";
    SAVE_STOP: Int = "unset", Diag, Diagnostic, Value,
        "Test input: step number at which the save crash-test child stops for good";
    SEMANTICS_REPORT: String = "unset", Diag, Diagnostic, Value,
        "Test input: file path where the semantics test writes its report";
    SHADER: String = "unset", Diag, Diagnostic, Value,
        "Tool input: path of a dumped shader whose first DXIL-part program the disasm example decodes";
    STAGE: Enum = "vs", Diag, Diagnostic, Value,
        "Tool input: stage for the guess example; ps = pixel, anything else = vertex";
    TEST_CLOCK_RATE: Float = "unset", Diag, Diagnostic, Value,
        "Test input: marks the clock test's child process and gives the clock rate it must see";
    TITLE_MESH_PAIRS: String = "unset", Diag, Diagnostic, Value,
        "Test input: file of mesh and pixel shader hash pairs to link-check; unset checks four built-in pairs", requires TITLE_SHADERS;
    TITLE_SHADERS: String = "unset", Diag, Diagnostic, Value,
        "Test input: folder of the title's shader containers (<stage>_<hash>.bin); unset skips the mesh link tests";
    UCRT_IMPORTS: String = "unset", Diag, Diagnostic, Value,
        "Test input: path to a dry-run import list; the test checks that every ucrt import in it is served";
    VS: String = "unset", Diag, Diagnostic, Value,
        "Tool input: path of a vertex shader container for the pair example";
    WAVE32: Bool = "off", Diag, Diagnostic, Set,
        "Tool input: the disasm example decodes the code piece as wave32";
    WRITE_DXIL: String = "unset", Diag, Diagnostic, Value,
        "Tool input: path where the baremetal-metal --demo binary writes the compiled DXIL test fixture";
    XMA_REFERENCE: String = "unset", Diag, Diagnostic, Value,
        "Test input: folder of mono/stereo XMA data with reference PCM decodes for the ignored decoder test";
    XMA_STREAMS: String = "unset", Diag, Diagnostic, Value,
        "Test input: folder of saved *.xma streams with *.ctx words for the ignored stream-walk test";
}

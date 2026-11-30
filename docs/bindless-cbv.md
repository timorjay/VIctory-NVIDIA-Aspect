# Constant buffer tables kept in place (`VICTORY_CBV_IN_PLACE`)

A design note, written from the code at `8eb1639a` before the switch was implemented. Off by default; read once at
start, because it changes the translation of every program that reads a constant buffer through the view heap.

## The problem

The title's recording threads spend their time binding. A profile on an RTX 5070 (launcher defaults) put
`draw::State::tables` in 37 % of their samples and `descriptor::host::HostHeap::make_listed` in 18 % (view making
8 %, thread-local and hash work about 4 %). The frame line of `8eb1639a` (`FRESH_WHY`, `CBV_ALIGN`) says why: of
about 51,000 tables bound a frame, about 34,000 are made afresh only because they hold a constant buffer view. A
fresh table takes dynamic slots, has every entry made per list (`make_listed`), and has its constants copied to
upload memory at submission (`HostList::constants_held`, a `Step::Fill` each). The reason is alignment: the host
wants a constant buffer view on 256 bytes, the console on 16 (`HostHeap::constant_at`, `make_twinned`'s
`View::Constant` arm, which refuses anything else). Only 9 % of these views are at 256-byte aligned addresses; the
other 91 % are on 16. Tables of other views stay in place: their entries point at our mirror of the title's own heap
(`State::table_entry`, `HostHeap::mirror`), and what they read is brought up to date by `draw::readable` (a refresh
of the host copy's range, at submission).

## What is there already

- **No descriptor table ranges.** Translated programs do not reach table views through root signature ranges: a table
  root parameter is a user-data dword holding the table's place, and the program indexes the view heap itself
  (SM 6.6 `createHandleFromHeap`, `lower.rs` `handle`/`heap_index`). The host root signature (`pipeline/host.rs`)
  has user-data root constants, the title's root CBVs, SRVs and UAVs, and static samplers. So **root signatures do
  not change**: nothing declares a table range as CBV, and nothing need declare one as SRV. What changes is the
  handle's annotation in the program and the descriptor in the slot, which must agree.
- **Where a translated program reads constants through the heap.** Three places in `lower.rs`, all
  `handle(.., (13, 0x1_0000))` then `cbufferLoadLegacy`:
  1. `smem`, a scalar buffer load (`s_buffer_load_dword*`) through a table's descriptor whose used-resource entry is
     not an SRV (rows by constant offset, else `cbuffer_dword`);
  2. `smem`, a buffer picked from the heap by an index (`ResourceHeap`), guarded by the host's table of strides: a
     raw read where the slot is a buffer view, a constant-buffer read where it is not (or is marked constant);
  3. the vector buffer loads (`buffer_load_dword*`, not typed) through an entry of kind CBV: a constant array
     indexed per lane, each dword by `cbuffer_dword`.
  Root CBVs are `Source::Built` (`root_cbv_handle`, `createHandleFromBinding`), the user data is its own constant
  buffer: the translator tells them from heap reads by the descriptor's source, so they stay as they are.
- **Raw twins** (`HostHeap::twin`, `raw_twins`, `TWINS_ON`, `shader::raw_views`): on a host whose view heaps take
  2^22 views (AMD), slot `i` has a raw buffer view of the same bytes at `RAW_TWINS + i`, and programs read buffers
  they pick from the heap, and tables' buffers they read as raw bytes, there (`Lower::raw_twin`, bounded reads). A
  constant buffer's twin is the same view again in `make_twinned`, a raw view in `constant_at`. **Twins are off on
  NVIDIA** (heaps of 2^20 views): no help there, and a design that relies on them would do nothing on the card this is
  for. They are kept consistent below: on AMD a table read as raw bytes goes to the twin, so a constant buffer's twin
  must be the raw view too.
- **Constants on their host copy** (`VICTORY_DIRECT_CONSTANTS`, `host/direct.rs`): a fresh table's constant view may
  be shown on the host copy of the title's memory, with a refresh at the draw's place instead of the fill, and given
  back to the fill at submission where that would read other bytes than the fill (a CPU step behind the fill, a copy
  through another host copy, the card ahead of the draw in the same submission, flights). Only on 256 bytes, and it
  keeps the table fresh: it saves the submitting thread's fills, not the recording threads' table work.
- **Root views on host copies** (`draw::root_view`): a title root CBV is bound on its host copy and refreshed at the
  draw's place. The coherence model this note uses for table constants is that one, and the one every table SRV of
  a buffer already has.

## The change

With `VICTORY_CBV_IN_PLACE=1`:

- **Translator.** Every constant buffer read through the view heap (the three places above) is a raw buffer read:
  the handle is annotated as a raw buffer (`(11, 0)`), and each dword is a `rawBufferLoad` at its byte (the dword
  address, low two bits cleared as the console's scalar loads do; a scalar load of several dwords as one call per
  four with `VICTORY_SHADER_OPT`'s wide loads, as an SRV's). Heap reads only (`Source::Loaded`/`Fetched` leaves,
  their phis and selects); root CBVs and user data stay `cbufferLoadLegacy`. A table's raw read still goes through
  `raw_twin`, so on AMD it reads the twin, as a table's raw buffer does.
- **Mirror.** A slot whose title record is a CBV is made as a raw SRV: `R32_TYPELESS`, `D3D12_BUFFER_SRV_FLAG_RAW`,
  over the host copy of the title memory at the record's address, `FirstElement` = its byte offset in the copy / 4,
  `NumElements` = its size rounded up to 16 bytes, at most 64 KiB (the most a constant buffer view showed;
  `constant_bytes`), and no further than the copy's end. A raw view needs its offset on 16 bytes
  (`D3D12_RAW_UAV_SRV_BYTE_ALIGNMENT`); a view that is not on 16 in its copy gets a copy of its own bytes
  (`view_home`, `shadow::exact`), as buffer views off their elements do. The twin is the same raw view. A record the
  host cannot show (no copy, size 0) is a null raw buffer view (`null_for`), not a null CBV.
- **Dynamic slots.** `HostHeap::constant_at` (fresh tables, `VICTORY_DIRECT_CONSTANTS`' slots at submission, card
  steps, UMA) makes the same raw view over the memory it is given (256-aligned upload memory or a host copy), so a
  table that is still fresh for another reason reads the same kind of descriptor. A constant buffer the list could
  not copy gets a null raw view.
- **Binding.** `State::tables` no longer makes a table fresh because it holds a constant buffer view. It stays fresh
  for a 16-bit view shown converted, for reaching past the host heap's end, and, to be safe, when the program picks
  views of that table by an index (`RootIndexedView`): the in-place path makes only the entries the used-resource
  list names, the fresh path also the slots the index selects. The CBV entries of an in-place table go through
  `table_entry` like the others: `mirror` makes the slot when its record changed, and `readable` brings the range up
  to date.
- **Coherence.** `readable` (kind CBV, a `View::Constant`) refreshes the bytes the slot shows: the same host copy
  (`view_home` of the same range, the one `mirror` made the view on), `[address, address + rounded size)`, a
  `Step::Refresh` at the draw's place, once per list and range (`defer_refresh`'s set). That replaces the fill. This
  is the model of every table SRV of a buffer and of root CBVs: the host copy holds title memory as of the
  submission, the card's own writes through that copy in queue order, flights handled by `stale_under_flights` /
  `VICTORY_LATE_WAIT` as for every copy.
- **Shader cache and pipelines.** The switch is read once in `victory_shader::emit::cbv_in_place`, by the translator
  and the host alike. `shader_cache::build` hashes a marker into the translation key **only when it is on**, so with it
  off the key, the pipeline book's `fingerprint` and the translations are what the same translator gives without the
  switch. (The translator's own sources are in the key, `build.rs`: a build of this change translates everything once
  more either way.) The pipeline library
  names pipelines by their translated code and root signature: different code, different names. The paired-wave
  override (`VICTORY_PAIRED_SHADER_DIR`, diagnostics) is not used with the switch on (its programs read CBVs).
- **Diagnostics.** The frame line's table count gains "kept in place with a constant buffer view N
  (VICTORY_CBV_IN_PLACE)": tables with a CBV entry that were bound in place.

## Risks

- **GPU cost of raw loads.** NVIDIA serves `cbufferLoadLegacy` with uniform addresses from its constant cache (and
  the uniform datapath); a raw SRV load is a memory load through L1, even when the address is uniform. Programs that
  read many constants per pixel (lighting, post) may get slower on the card. The recording threads are the frame's
  wall today, so a small GPU cost may still win; it must be measured (GPU time on the frame line, the in-run A/B
  cannot toggle this switch: two runs).
- **The submitting thread's refresh.** Each in-place CBV is a refresh step at submission instead of a fill: about as
  many steps (both are once per list and range), a refresh consults the write watch and copies only what changed,
  merged per copy with the submission's other refreshes. Constants the title keeps in memory no host copy covers yet
  get one on first use (`shadow::find` copies the whole title buffer that holds them, once); the ring of constants in
  the title's big heap has one already (the skinning passes read it). Where the ring lies under flights' declared
  writes the submission waits as it does for the fills now (direct.rs: the wait moves rather than goes).
- **What the draw reads differs in the cases direct.rs gives back**: a CPU step later in the same submission writing
  the bytes, a copy through another host copy, the card writing them earlier in the submission. In place, the draw
  reads the host copy as the queue leaves it (as on the console, and as `VICTORY_DIRECT_CONSTANTS_ORDER=1` does); the
  fill read the bytes as of its place. Captures against the switch off must be compared.
- **16-byte addresses.** All of the measured views are on 16 bytes (`CBV_ALIGN`: none less), so their offsets in a
  copy that starts on 16 are too. A copy whose start is not on 16, or a view off 16, takes `shadow::exact` (a copy of
  its own bytes per range), which costs a copy and a lookup per range; counted by the existing exact-copy counters.
- **Size.** A view shows at most 64 KiB, as before; past its size it reads zeros (before: up to the 256-byte round,
  whatever the upload memory held). Reads past 64 KiB read zeros as before.
- **A slot written while a list is in flight.** An in-place slot is shared: when a later draw finds its record changed
  it remakes the slot at once, and a list recorded earlier but not yet run reads the new view. A fresh table held its
  own copy. This is the hazard every in-place table already has; it is safe as long as the title rewrites a slot only
  after the work that read it is done (its fences are ours). The bytes behind it are the same question (refreshes are
  shared by the lists that read a range).
- **Ranges of several CBVs.** A used-resource entry names the first slot of a range. The in-place path mirrors and
  refreshes the named slots; a CBV range of several views would leave the others to the heap's own mirroring
  (without a refresh of their bytes). The fresh path has the same limit (it makes slots up to the last named one), so
  this adds no new hole, but a table of several CBVs under one entry would read stale constants in place where it
  read the bytes of the last named slot's neighbours before. Watch the picture.
- **Constant buffers picked from the heap** (`ResourceHeap`, not a table): their slots become raw views too (the
  program reads them raw), but nothing refreshes their bytes at a draw, as nothing did before (the buffer pass over
  picked views looks only at slots with a stride; a constant buffer view has none). Before, such a slot was a constant
  buffer view only where it was on 256 bytes, else null; now it shows the host copy as the last draw that read it
  through a table left it.
- **Every program changes.** All programs reading constants through the heap are translated again (a cold cache, a
  cold pipeline library for them). Measure with a warm second run.

## What to check in a run

- The log: "VICTORY_CBV_IN_PLACE: constant buffer views are raw views of their bytes, ..." once at start; no
  "constant buffer not 256-byte aligned on the host" (that refusal is gone with the switch on); "constant buffer view
  with no raw view on its host copy" at most rarely; no rise of "buffer view not on an element of its host copy".
- The frame line (diagnostics): "tables per frame: ... made afresh for a constant buffer view N" falls from about
  34,000 to the few picked by index, and "kept in place with a constant buffer view N (VICTORY_CBV_IN_PLACE)" takes
  them; "constant buffer views in fresh tables per frame" falls with it, and so does the dynamic slots' use.
- Captures of the opening cutscene and the fixed route against the switch off (A/B over two runs).
- Recording threads' time (profile, `State::tables`, `make_listed`), the submitting thread's time, and GPU time.

# Binding on the title's recording threads: an audit

What `State::bind` (`crates/victory-gpu/src/draw.rs`) and the indirect path (`State::execute_indirect`, same file,
and `crate::indirect`) do for each draw, dispatch and indirect execution, and which of it repeats with the same inputs
from one draw to the next. This work runs on the title's own command-list threads, inside its list calls. An earlier
profile (CHANGES.md "CPU list, first round": `VICTORY_PROFILE`, 2 ms samples over 30 s of the world) put a third of
those threads' samples in `State::bind`, mostly under `execute_indirect`, and 14 % in descriptors made for indirect
draws (`make_listed`, `buffer_srv`). A capture frame of gameplay had 4,809 indirect executions (3,523 mesh draws,
948 dispatches, 338 draws), and a frame of the world 5,600 to 11,400 draws.

This audit was made by reading the code at `cffdea9`; no profile was run for it. Counts per draw are what the code
does, not measured times. What was cut is in "Switches" below; each is off by default.

Already done or tried before (CHANGES.md "Tried and taken out", "Looked at, not changed") and not repeated here: a
thread-local view cache for table entries; a draw's vertex and index views kept; the targets' states skipped when the
list changed nothing; a lock skip in `keep_ref`.

## The path of one indirect mesh draw

`list.rs` `execute_indirect` → `with_state` (the title list's state mutex) → `State::execute_indirect`:

| Step | What it does | Locks, lookups, allocations | Same inputs as the draw before? |
|---|---|---|---|
| `host_pipeline(self.pipeline)` | pipeline lookup | pointer reads, `make::ready` | yes, for the draws of one pipeline |
| `shadow::find_any(arguments, len)` | host copy of the argument buffer | thread-local quick answer, else the buffers map's read lock | the buffer yes, the address no (records walk the buffer) |
| `host_signature(kind, stride)` | command signature | thread-local list | yes (cached already) |
| `launched` (mesh, no count, launch stage on) | `launch_stage` (a second pipeline lookup), `args.refresh`, `prepare_for`, `launch_order` (`first_use`: the list's deferred mutex), one `launch::record` per record: 3 root arguments and `DispatchMesh` | as listed | the launch parameters change per record by design |
| batch (`batched`) | `first_use` (deferred mutex), `table.place` | an `argument_copies` lock and three vectors only when a batch opens | no, a new record each time |
| window (`windows`, off by default) | `first_use`, `args.refresh`, the clamp when no window has the record | the clamp: compute root signature, 5 root arguments, a dispatch, barriers | no |
| `prepare_for` | `host_pipeline_for` (a third lookup), `bind`, vertex views (one `find_any` and one refresh each), the index view, one `ensure_state` per target and the depth target | the refreshes: the list's deferred mutex and a set insert each | mostly yes (see below) |
| `ExecuteIndirect` | the call | | |

The clamp and a batch that opens set the compute root signature and pipeline of their own; `host_roots[1]` and
`host_pipeline` are cleared then, so the next dispatch sets its root signature again. Draws are not affected (their
root signature is the graphics one).

## `State::bind`, per draw or dispatch

| Step | What it does | Per draw | Same inputs as the draw before? |
|---|---|---|---|
| `early_textures` | the once-a-frame and bake texture passes | two frame atomics | yes, nothing to do but the check |
| `card_state.swap` | a texture detiled on the card since | an atomic | |
| heaps | `SetDescriptorHeaps` when the title's heaps changed | a vector only then | yes, skipped already |
| root signature | `Set*RootSignature` when another one is bound | | yes, skipped already |
| pipeline | `SetPipelineState`, `bind_pipeline` (deferred mutex) when another one is bound | | yes, skipped already |
| per stage: `tables` | see the next table | | |
| per stage: `memory_ready` (shaders that read title memory by address) | root view and view addresses, root constants, `memory::ready` | **three vectors built** (addresses, written, constants) | the contents mostly yes |
| per stage: user data | the words computed (`host_word`, `user_value`; `USER_VIEW_BIAS` does a `shadow::find`), **`Set*Root32BitConstants`** | a 64-word array on the stack | **mostly the same words** (same pipeline, same tables and constants) |
| per stage: root CBVs and SRVs | `root_view`: `shadow::find`, `refresh`; **`Set*RootConstantBufferView`/`ShaderResourceView`** | a lookup and a deferred-mutex insert each | **the address mostly the same** |
| per stage: one-view root SRV tables (`bounded_root_srvs`) | a hash lookup in `root_srv_slots`, `refresh`, **`Set*RootDescriptorTable`** | as listed | **the handle the same** for the same address in one list |
| per stage: root UAVs | as root SRV tables, with `gpu_writes` (deferred mutex) | as listed | **the handle the same** |
| per stage: the memory directory, the fault buffer, the stride table | **`Set*RootShaderResourceView`/`UnorderedAccessView`** | `heap_buffers`: `first_use` (deferred mutex) | **always the same** within a list |
| `twins_written` | depth twins written | the list's twins mutex | yes, nearly always nothing to do |

The driver calls in bold are the ones that set a root argument to the value the list already holds, draw after draw.
In D3D12 root arguments stay until they are set again or the root signature changes, so setting them again changes
nothing. With five or so root arguments a stage, two stages a draw and several thousand draws a frame, that is some
tens of thousands of driver calls a frame on the recording threads.

## `State::tables`, per table a stage reads

| Step | What it does | Per draw | Same inputs as the draw before? |
|---|---|---|---|
| tables that need no fresh slots (`table_entry`) | per entry: `heap_of`, `mirror` (its quick path: a `view_at` under the views table's read lock), `readable` (refresh or texture state), `slot_tabled` | a read lock per entry | yes, nearly always: the quick path is taken |
| fresh tables (constant buffers, halves, past the host heap) | the record words of the whole range hashed (`RecordHash`), `fresh_tables` looked up | one hash of `n` records | yes, for a table seen before in the list |
| a fresh table seen before in the list | with `VICTORY_READY_ONCE` (on), nothing if the list changed nothing since; else `descriptor::view` and `readable` per entry | read lock per entry | partly done already |
| a new fresh table | `HostHeap::dynamic` (**the heap's `next` mutex, shared by every recording thread**), per slot: `make_listed` (a hash lookup, one or two `CopyDescriptorsSimple`, `keep_ref`: the slot's mutex) or for constant buffers `place_constant`/`direct_constant`/`scratch_held`, `defer_constants`, `constant_at` (`CreateConstantBufferView`, a raw twin view, `keep_ref`) | `selected`: **a vector built** when the shader picks views by index | the views yes, the table no |
| a view not made yet in this recording (`make_listed` miss) | `make_twinned`: for a buffer view `buffer_srv`: `shadow::find`, `view_home`, `CreateShaderResourceView` twice (view and raw twin) | | **yes, when the thread made it already for an earlier recording, or for this one before another recording came between** |

`make_listed` keeps a thread's views for one recording: one recording id per thread, emptied when the thread makes a
view for another. A thread that records two lists in turn makes each view again at every turn. The title's culling
and lighting dispatches bind a table each that differs in one constant buffer from the last, so every dispatch makes
a fresh table of some thirty slots: thirty `make_listed` copies, and on a miss thirty view creations.

## Switches

| Switch | What it leaves out | Why the card sees the same | Counted |
|---|---|---|---|
| `VICTORY_BIND_DIRTY=1` | `Set*Root32BitConstants`, `Set*RootConstantBufferView`, `Set*RootShaderResourceView`, `Set*RootUnorderedAccessView`, `Set*RootDescriptorTable` with the value the list already holds (`draw/roots.rs`), as DXVK's dirty flags and vkd3d-proton's per-bind-point root parameters | root arguments are command list state kept until set again or until the root signature changes; the record starts anew at every root signature set (and for any other than its own); tables are `DESCRIPTORS_VOLATILE \| DATA_VOLATILE` and root views `DATA_VOLATILE`, so the card reads descriptors and data at execution; our command signatures have no root arguments; the dispatch threads word written after `bind` is forgotten | arguments set and left out a frame |
| `VICTORY_BIND_SCRATCH=1` | the vectors `memory_ready` and `tables` built per draw: kept in the list state, emptied and filled again | the same values in the same order | vectors filled so |
| `VICTORY_LISTED_KEEP=1` | views made again when a thread comes back to a recording: a thread keeps up to four recordings' views | a view is still only copied into slots of the recording that made it, from the words it was made from; only the time it may stand, with other recordings between, is longer | views made and copied, a thread's switches to another recording and back to one of its last four, and views made again that the thread made in an earlier recording of the frame (all with the switch off too) |

The listed counters say whether `VICTORY_LISTED_KEEP` can pay at all: if "back to one of its last four" is near zero
in a run with the switch off, threads do not interleave recordings and the switch does nothing.

## Looked at, not changed

- **A cache of views across recordings** (keyed by the record words, or by resource, offset, size and format, for
  a frame): the last counter of `VICTORY_LISTED_KEEP`'s line says how many views it would save. It is not exact as
  it stands: a view is made from the host copy `shadow::find` gives for its address, the copy's home
  (`view_home`), and for textures the host copy, its first level with memory (`first_shown`) and its base level.
  Any of these may change between two recordings (a copy replaced or grown, levels streamed in, a texture evicted and
  made again), and a view kept from before would show the old resource. A cache across recordings needs a stamp
  that each of those changes moves; with one, the same check (stamp unchanged) makes a reuse exact.
- **The heap's dynamic slots** (`HostHeap::dynamic`): one mutex for every recording thread, taken for each fresh
  table. A per-thread block of slots taken at once and handed out within it would take it once per block; the slots
  go back per table when the list has run (`release_dynamic`), so the blocks need counting. Not done: it changes
  where tables lie in the heap (the same bytes, other slots), which is fine for the card but needs its own check
  against running out of slots (`a draw whose descriptor table found no free slots is dropped`).
- **Refreshes of the same range in the same list**: each `refresh` takes the list's deferred mutex and inserts into
  a set that already holds the range. A memo of the last ranges in the list state, valid until the list next writes
  title memory (`Deferred::title_written` clears the set), would skip the lock; it needs a generation of that
  clearing visible to the state. Not done here (host.rs is shared with other packages).
- **Three pipeline lookups for one mesh draw** (`host_pipeline`, `launch_stage`, `host_pipeline_for`): pointer reads
  and `OnceLock` gets; not worth a change.
- **Descriptor copies of a fresh table in one call**: `make_listed` makes one or two `CopyDescriptorsSimple` per
  slot; one `CopyDescriptors` with the table's ranges would write the same bytes in one call. Not done: the copies
  sit between each slot's twin flag and `keep_ref`, and nothing says the calls, not the misses, are the cost.

## What must be checked in the title

For each switch, with the baseline profile (Series S 1080p, warm cache, `scripts/autotest.ps1` from the same save):

- Captures identical with the switch on and off at the same frames (the opening cutscene and the world).
- One run with the D3D12 debug layer (`VICTORY_D3D12_DEBUG=1`) and the switch on: no new messages, in particular none
  about root arguments not set before a draw or dispatch (`VICTORY_BIND_DIRTY`).
- The frame lines: `root arguments per frame` (how many were left out), `views of lists' tables per frame`
  (switches, returns, views made again).
- If a profile is run (`VICTORY_PROFILE`): the recording threads' samples in `State::bind` and in
  `make_listed`/`buffer_srv`, and their milliseconds a frame, against a run with the switches off; `VICTORY_AB`
  phases of about 23 s, compared against the scene's load (draws a frame).

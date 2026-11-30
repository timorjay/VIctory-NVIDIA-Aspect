//! The console's audio DSP (`chad.dll`): streams that convolve blocks of
//! float samples with an impulse response (reverb), or run other block
//! transforms, on a coprocessor.
//!
//! A title connects once with a memory block for the DSP, activates
//! streams, and submits one command per block (gains, an input and an
//! output buffer). Activation hands back a status block whose second word is
//! the ticket of the last completed command and whose fourth is its result;
//! the title checks it one block later and treats a late command as an
//! overrun. Commands complete when submitted here.
//!
//! Mono convolutions of 1024-frame blocks, the only kind the title has been
//! seen to use, are computed here ([`convolve`]): reverb, and the speakers in
//! the world (TVs, radios, the caller's voice in a phone call), whose sound
//! goes through the DSP alone. Without it a caller off screen was silent.
//! `VICTORY_DSP_CONVOLVE=0` turns that off. From trustno1-coder/VIctory-NVIDIA
//! PR #77 (Omnicrash, eca45ac2fd); the same fix is in foxhound 4349ab56
//! (issue #24), TaynanGT, RAZDA4A-XEN #58 and #75, Marvisak#3545 and
//! fxceless #1491.
// shortcut: stereo and 512-frame convolutions and the other block transforms
// are not computed; their outputs are zeros.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};

use super::xasync::E_INVALIDARG;
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

mod convolve;

/// Whether mono convolutions are computed (`VICTORY_DSP_CONVOLVE=0`: not).
fn convolve_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_DSP_CONVOLVE").is_none_or(|v| v != "0"))
}

/// What the computed convolutions are scaled by: `VICTORY_DSP_GAIN`, else 2.
/// The hardware's own scaling is not known. With the textbook 1/2048 of the
/// inverse FFT, TVs and phone calls sounded quiet next to the rest of the
/// mix; twice that sounded right by ear (PR #77).
const GAIN: f32 = 2.0;

fn gain() -> f32 {
    static GAIN_SET: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *GAIN_SET.get_or_init(|| parse_gain(std::env::var("VICTORY_DSP_GAIN").ok().as_deref()))
}

/// `VICTORY_DSP_GAIN`'s value: a finite number, else [`GAIN`].
fn parse_gain(value: Option<&str>) -> f32 {
    value
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|g| g.is_finite())
        .unwrap_or(GAIN)
}

const E_POINTER: HRESULT = 0x8000_4003_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;

const CONVOLUTION: u32 = 1;
/// Option bits that need a stereo stream, and one convolution refuses.
const STEREO_OPTIONS: u32 = 2 | 8;
const NOT_FOR_CONVOLUTION: u32 = 4;

pub struct Dsp {
    max_streams: u32,
    active: Mutex<u32>,
}

/// What activation describes.
#[repr(C, packed)]
pub struct StreamDesc {
    kind: u32,
    options: u32,
    frames: u32,
    channels: u32,
    ir_floats: u32,
    ir: *const f32,
}

/// The status block a stream's owner polls, from threads of its own while
/// another submits: atomics, so the words are published, not raced
/// (fuzeofficial's fba29a4a9b).
#[repr(C)]
pub struct Status {
    submitted: AtomicU32,
    completed: AtomicU32,
    reserved: AtomicU32,
    result: AtomicI32,
}

// The layout the title reads.
const _: () = {
    assert!(size_of::<Status>() == 16);
    assert!(align_of::<Status>() == 4);
    assert!(std::mem::offset_of!(Status, submitted) == 0);
    assert!(std::mem::offset_of!(Status, completed) == 4);
    assert!(std::mem::offset_of!(Status, reserved) == 8);
    assert!(std::mem::offset_of!(Status, result) == 12);
};

/// What a submission changes, under the stream's lock.
struct SubmitState {
    /// The last ticket handed out.
    last: u32,
    /// Set for a stream whose convolution is computed.
    convolver: Option<convolve::Convolver>,
}

pub struct Stream {
    dsp: *mut Dsp,
    frames: u32,
    channels: u32,
    /// Serialises submissions, so tickets go up one at a time, the
    /// convolution's state is never raced, and each output block is finished
    /// before `status.completed` publishes it.
    submit: Mutex<SubmitState>,
    status: Box<Status>,
}

/// One block of work.
#[repr(C)]
pub struct Command {
    gains: [f32; 2],
    input: *const f32,
    output: *mut f32,
    reserved: u64,
}

pub extern "system" fn XDspConnectWithMaximumStreamLimit(
    base: *mut c_void,
    base_length: u32,
    ir_seconds: u32,
    max_streams: u32,
    max_channels: u32,
    out: *mut *mut Dsp,
) -> HRESULT {
    if base.is_null()
        || !(0x1_0000..=0x1F40_0000).contains(&base_length)
        || ir_seconds > 0x80
        || max_streams > 0x100
        || max_channels > 2
    {
        return E_INVALIDARG;
    }
    if out.is_null() {
        return E_POINTER;
    }
    tracing::info!(
        base_length,
        ir_seconds,
        max_streams,
        max_channels,
        "audio DSP connected"
    );
    let dsp = Box::new(Dsp {
        max_streams,
        active: Mutex::new(0),
    });
    // SAFETY: checked non-null.
    unsafe { out.write(Box::into_raw(dsp)) };
    S_OK
}

pub extern "system" fn XDspDisconnect(dsp: *mut Dsp) -> HRESULT {
    if dsp.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: made by `XDspConnectWithMaximumStreamLimit`; disconnected
    // once, after its streams.
    drop(unsafe { Box::from_raw(dsp) });
    S_OK
}

fn valid(desc: &StreamDesc) -> bool {
    let (kind, options, frames, channels) = (desc.kind, desc.options, desc.frames, desc.channels);
    let shape = if kind == CONVOLUTION {
        (1..=2).contains(&channels)
            && matches!(frames, 0x200 | 0x400)
            && options & NOT_FOR_CONVOLUTION == 0
    } else {
        channels == 1 && matches!(frames, 0x200 | 0x400 | 0x800)
    };
    shape && (options & STEREO_OPTIONS == 0 || channels == 2)
}

pub extern "system" fn XDspActivate(
    dsp: *mut Dsp,
    desc: *const StreamDesc,
    status: *mut *const Status,
    stream: *mut *mut Stream,
) -> HRESULT {
    if status.is_null() || stream.is_null() {
        return E_POINTER;
    }
    if dsp.is_null() || desc.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null; the title passes its description.
    let desc = unsafe { &*desc };
    if !valid(desc) {
        return E_INVALIDARG;
    }
    let (kind, options, frames, channels) = (desc.kind, desc.options, desc.frames, desc.channels);
    let (ir, ir_floats) = (desc.ir, desc.ir_floats);
    let convolver = if convolve_on()
        && kind == CONVOLUTION
        && channels == 1
        && frames == 0x400
        && !ir.is_null()
        && ir.is_aligned()
    {
        // SAFETY: the title's description says the impulse response holds
        // this many floats; checked non-null and aligned.
        convolve::Convolver::new(unsafe { std::slice::from_raw_parts(ir, ir_floats as usize) })
    } else {
        None
    };
    tracing::debug!(
        kind,
        options,
        frames,
        channels,
        ir_floats,
        computed = convolver.is_some(),
        "audio DSP stream activated"
    );
    {
        // SAFETY: a connection from `XDspConnectWithMaximumStreamLimit`.
        let dsp = unsafe { &*dsp };
        let mut active = dsp.active.lock().unwrap_or_else(|e| e.into_inner());
        if *active >= dsp.max_streams {
            return E_OUTOFMEMORY;
        }
        *active += 1;
    }
    let new = Box::new(Stream {
        dsp,
        frames: desc.frames,
        channels: desc.channels,
        submit: Mutex::new(SubmitState { last: 0, convolver }),
        status: Box::new(Status {
            submitted: AtomicU32::new(0),
            completed: AtomicU32::new(0),
            reserved: AtomicU32::new(0),
            result: AtomicI32::new(S_OK),
        }),
    });
    let raw = Box::into_raw(new);
    // SAFETY: checked non-null; `raw` stays allocated until
    // `XDspDeactivate`, and the status pointer is taken from it after the box
    // gave up ownership, so the title's reads never alias a unique borrow.
    unsafe {
        status.write(std::ptr::from_ref(&*(*raw).status));
        stream.write(raw);
    }
    S_OK
}

pub extern "system" fn XDspDeactivate(stream: *mut Stream) -> HRESULT {
    if stream.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: made by `XDspActivate`; deactivated once.
    let stream = unsafe { Box::from_raw(stream) };
    // SAFETY: the connection outlives its streams.
    let dsp = unsafe { &*stream.dsp };
    *dsp.active.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
    S_OK
}

/// A command's two scales: frame `i` of the block is multiplied by
/// `begin + i * (end - begin) / frames` (both 1.0: unchanged), a ramp from
/// the begin scale to the end scale across the block. From capibawa
/// 03183b829a (in trustno1-coder/VIctory-NVIDIA): only the begin scale was
/// applied, as a constant gain, so a fade stepped once a block.
fn ramp(output: &mut [f32], frames: u32, channels: u32, [begin, end]: [f32; 2]) {
    if (begin, end) == (1.0, 1.0) || frames == 0 {
        return;
    }
    let step = (end - begin) / frames as f32;
    let channels = channels.max(1) as usize;
    for (i, frame) in output.chunks_mut(channels).enumerate() {
        let scale = begin + i as f32 * step;
        frame.iter_mut().for_each(|s| *s *= scale);
    }
}

/// Whether two blocks of `samples` floats share memory.
fn overlaps(a: *const f32, b: *const f32, samples: usize) -> bool {
    let bytes = samples * size_of::<f32>();
    let (a, b) = (a as usize, b as usize);
    a < b.saturating_add(bytes) && b < a.saturating_add(bytes)
}

/// Completes the command at once: its output block is the convolution where
/// it is computed, silence otherwise. Submissions to one stream take its
/// lock in turn; `submitted` is published as the command is taken, and
/// `completed` (Release) once its output block and result are written, so a
/// title thread that reads `completed` sees the block (fuzeofficial's
/// fba29a4a9b, trustno1-coder/VIctory-NVIDIA PR #2426).
pub extern "system" fn XDspSubmitCommand(
    stream: *mut Stream,
    command: *const Command,
    ticket: *mut u32,
) -> HRESULT {
    if stream.is_null() || command.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: a stream from `XDspActivate`, the title's command. Shared:
    // other threads read its status block and may submit too.
    let (stream, command) = unsafe { (&*stream, &*command) };
    let mut submit = stream.submit.lock().unwrap_or_else(|e| e.into_inner());
    let next = submit.last.wrapping_add(1);
    submit.last = next;
    stream.status.submitted.store(next, Ordering::Release);
    let samples = (stream.frames * stream.channels) as usize;
    if !command.output.is_null()
        && !command.input.is_null()
        && command.output.is_aligned()
        && command.input.is_aligned()
        && let Some(convolver) = submit.convolver.as_mut()
    {
        // SAFETY: the title's input buffer holds one block of the stream;
        // checked non-null and aligned.
        let input = unsafe { std::slice::from_raw_parts(command.input, samples) };
        // A block convolved in place: its input is copied first, so that no
        // slice of it is alive beside the output's.
        let copy;
        let input = if overlaps(command.input, command.output, samples) {
            copy = input.to_vec();
            &copy[..]
        } else {
            input
        };
        // SAFETY: the title's output buffer holds one block of the stream;
        // checked non-null and aligned, and apart from `input`.
        let output = unsafe { std::slice::from_raw_parts_mut(command.output, samples) };
        convolver.process(input, output, gain());
        ramp(output, stream.frames, stream.channels, command.gains);
    } else if !command.output.is_null() {
        // SAFETY: the title's output buffer holds one block of the stream.
        unsafe { std::ptr::write_bytes(command.output, 0, samples) };
    }
    stream.status.result.store(S_OK, Ordering::Relaxed);
    // Pairs with the title's reads of `completed`: the output block and
    // `result` are visible before `next` is.
    stream.status.completed.store(next, Ordering::Release);
    drop(submit);
    if !ticket.is_null() {
        // SAFETY: optional out parameter.
        unsafe { ticket.write(next) };
    }
    S_OK
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "dsp",
        dlls: &["chad.dll"],
        exports: vec![
            hle_export!(XDspConnectWithMaximumStreamLimit),
            hle_export!(XDspDisconnect),
            hle_export!(XDspActivate),
            hle_export!(XDspDeactivate),
            hle_export!(XDspSubmitCommand),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn convolution_stream_as_the_title_drives_it() {
        let mut base = vec![0u8; 0x10_0000];
        let mut dsp = std::ptr::null_mut();
        assert_eq!(
            XDspConnectWithMaximumStreamLimit(
                base.as_mut_ptr().cast(),
                0x10_0000,
                24,
                0x80,
                1,
                &mut dsp
            ),
            S_OK
        );
        let ir = vec![0f32; 0x800];
        // Stereo convolution with option 2, as the title asks for.
        let desc = StreamDesc {
            kind: CONVOLUTION,
            options: 2,
            frames: 0x400,
            channels: 2,
            ir_floats: 0x800,
            ir: ir.as_ptr(),
        };
        let (mut status, mut stream) = (std::ptr::null(), std::ptr::null_mut());
        assert_eq!(XDspActivate(dsp, &desc, &mut status, &mut stream), S_OK);
        let mut output = vec![1f32; 0x800];
        let input = vec![0.5f32; 0x800];
        let command = Command {
            gains: [1.0, 1.0],
            input: input.as_ptr(),
            output: output.as_mut_ptr(),
            reserved: 0,
        };
        let mut ticket = 0;
        assert_eq!(XDspSubmitCommand(stream, &command, &mut ticket), S_OK);
        // SAFETY: the stream's status block.
        let (completed, result) = unsafe {
            (
                (*status).completed.load(Ordering::Acquire),
                (*status).result.load(Ordering::Acquire),
            )
        };
        assert_eq!((completed, result), (ticket, S_OK));
        assert!(output.iter().all(|&s| s == 0.0));
        assert_eq!(XDspDeactivate(stream), S_OK);

        // Mono streams refuse stereo options; transforms are mono only.
        let bad = StreamDesc {
            channels: 1,
            ..desc
        };
        assert_eq!(
            XDspActivate(dsp, &bad, &mut status, &mut stream),
            E_INVALIDARG
        );
        let transform = StreamDesc {
            kind: 2,
            options: 0,
            channels: 1,
            ir_floats: 0,
            ir: std::ptr::null(),
            ..desc
        };
        assert_eq!(
            XDspActivate(dsp, &transform, &mut status, &mut stream),
            S_OK
        );
        assert_eq!(XDspDeactivate(stream), S_OK);
        assert_eq!(XDspDisconnect(dsp), S_OK);
    }

    #[test]
    fn a_mono_convolution_is_computed() {
        let mut base = vec![0u8; 0x10_0000];
        let mut dsp = std::ptr::null_mut();
        assert_eq!(
            XDspConnectWithMaximumStreamLimit(
                base.as_mut_ptr().cast(),
                0x10_0000,
                24,
                0x80,
                1,
                &mut dsp
            ),
            S_OK
        );
        // A response of one sample, 0.5, two samples late.
        let ir = convolve::layout(&[0.0, 0.0, 0.5]);
        let desc = StreamDesc {
            kind: CONVOLUTION,
            options: 0,
            frames: 0x400,
            channels: 1,
            ir_floats: ir.len() as u32,
            ir: ir.as_ptr(),
        };
        let (mut status, mut stream) = (std::ptr::null(), std::ptr::null_mut());
        assert_eq!(XDspActivate(dsp, &desc, &mut status, &mut stream), S_OK);
        let input: Vec<f32> = (0..0x400).map(|i| (i % 7) as f32 / 7.0).collect();
        let mut output = vec![0f32; 0x400];
        let command = Command {
            gains: [1.0, 1.0],
            input: input.as_ptr(),
            output: output.as_mut_ptr(),
            reserved: 0,
        };
        let mut ticket = 0;
        assert_eq!(XDspSubmitCommand(stream, &command, &mut ticket), S_OK);
        for n in 2..0x400 {
            let want = input[n - 2] * 0.5 * gain();
            assert!(
                (output[n] - want).abs() < 1e-3,
                "sample {n}: {} vs {want}",
                output[n]
            );
        }
        // A scale from 1.0 down to 0.0 across the next block.
        let command = Command {
            gains: [1.0, 0.0],
            ..command
        };
        assert_eq!(XDspSubmitCommand(stream, &command, &mut ticket), S_OK);
        for n in 0..0x400 {
            let earlier = if n < 2 {
                input[0x400 - 2 + n]
            } else {
                input[n - 2]
            };
            let want = earlier * 0.5 * gain() * (1.0 - n as f32 / 0x400 as f32);
            assert!(
                (output[n] - want).abs() < 1e-3,
                "sample {n}: {} vs {want}",
                output[n]
            );
        }
        assert_eq!(XDspDeactivate(stream), S_OK);
        assert_eq!(XDspDisconnect(dsp), S_OK);
    }

    /// A transform stream of 512 frames, whose outputs are zeros.
    fn transform_stream(dsp: *mut Dsp) -> (*const Status, *mut Stream) {
        let desc = StreamDesc {
            kind: 2,
            options: 0,
            frames: 0x200,
            channels: 1,
            ir_floats: 0,
            ir: std::ptr::null(),
        };
        let (mut status, mut stream) = (std::ptr::null(), std::ptr::null_mut());
        assert_eq!(XDspActivate(dsp, &desc, &mut status, &mut stream), S_OK);
        (status, stream)
    }

    /// A connection for up to four streams.
    fn connect(base: &mut [u8]) -> *mut Dsp {
        let mut dsp = std::ptr::null_mut();
        assert_eq!(
            XDspConnectWithMaximumStreamLimit(
                base.as_mut_ptr().cast(),
                base.len() as u32,
                24,
                4,
                2,
                &mut dsp
            ),
            S_OK
        );
        dsp
    }

    #[test]
    fn concurrent_submits_hand_out_every_ticket_once() {
        const THREADS: usize = 4;
        const EACH: usize = 1000;
        const TOTAL: u32 = (THREADS * EACH) as u32;
        let mut base = vec![0u8; 0x10_0000];
        let dsp = connect(&mut base);
        let (status, stream) = transform_stream(dsp);
        let address = stream as usize;
        let start = std::sync::Barrier::new(THREADS);
        let mut tickets = Vec::with_capacity(TOTAL as usize);
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..THREADS)
                .map(|_| {
                    let start = &start;
                    scope.spawn(move || {
                        let mut output = vec![1f32; 0x200];
                        let mut mine = Vec::with_capacity(EACH);
                        start.wait();
                        for _ in 0..EACH {
                            let command = Command {
                                gains: [1.0, 1.0],
                                input: std::ptr::null(),
                                output: output.as_mut_ptr(),
                                reserved: 0,
                            };
                            let mut ticket = 0;
                            assert_eq!(
                                XDspSubmitCommand(address as *mut Stream, &command, &mut ticket),
                                S_OK
                            );
                            mine.push(ticket);
                        }
                        assert!(output.iter().all(|&s| s == 0.0));
                        mine
                    })
                })
                .collect();
            for handle in handles {
                tickets.extend(handle.join().unwrap());
            }
        });
        // SAFETY: the stream's status block, alive until deactivation.
        let status = unsafe { &*status };
        assert_eq!(status.submitted.load(Ordering::Acquire), TOTAL);
        assert_eq!(status.completed.load(Ordering::Acquire), TOTAL);
        tickets.sort_unstable();
        assert!(tickets.iter().copied().eq(1..=TOTAL));
        assert_eq!(XDspDeactivate(stream), S_OK);
        assert_eq!(XDspDisconnect(dsp), S_OK);
    }

    #[test]
    fn a_block_convolved_in_place() {
        let mut base = vec![0u8; 0x10_0000];
        let dsp = connect(&mut base);
        let ir = convolve::layout(&[0.0, 0.0, 0.5]);
        let desc = StreamDesc {
            kind: CONVOLUTION,
            options: 0,
            frames: 0x400,
            channels: 1,
            ir_floats: ir.len() as u32,
            ir: ir.as_ptr(),
        };
        let (mut status, mut stream) = (std::ptr::null(), std::ptr::null_mut());
        assert_eq!(XDspActivate(dsp, &desc, &mut status, &mut stream), S_OK);
        let input: Vec<f32> = (0..0x400).map(|i| (i % 5) as f32 / 5.0).collect();
        let mut block = input.clone();
        let command = Command {
            gains: [1.0, 1.0],
            input: block.as_ptr(),
            output: block.as_mut_ptr(),
            reserved: 0,
        };
        let mut ticket = 0;
        assert_eq!(XDspSubmitCommand(stream, &command, &mut ticket), S_OK);
        for n in 2..0x400 {
            let want = input[n - 2] * 0.5 * gain();
            assert!((block[n] - want).abs() < 1e-3, "sample {n}: {} vs {want}", block[n]);
        }
        assert_eq!(XDspDeactivate(stream), S_OK);
        assert_eq!(XDspDisconnect(dsp), S_OK);

        let a = [0f32; 8];
        assert!(overlaps(a.as_ptr(), a[4..].as_ptr(), 8));
        assert!(!overlaps(a.as_ptr(), a[4..].as_ptr(), 4));
    }

    #[test]
    fn tickets_wrap_around() {
        let mut base = vec![0u8; 0x10_0000];
        let dsp = connect(&mut base);
        let (status, stream) = transform_stream(dsp);
        // SAFETY: our stream; no other thread uses it.
        let ours = unsafe { &*stream };
        ours.submit.lock().unwrap().last = u32::MAX - 1;
        let command = Command {
            gains: [1.0, 1.0],
            input: std::ptr::null(),
            output: std::ptr::null_mut(),
            reserved: 0,
        };
        // SAFETY: the stream's status block, alive until deactivation.
        let status = unsafe { &*status };
        for expected in [u32::MAX, 0, 1] {
            let mut ticket = 123;
            assert_eq!(XDspSubmitCommand(stream, &command, &mut ticket), S_OK);
            assert_eq!(ticket, expected);
            assert_eq!(status.submitted.load(Ordering::Acquire), expected);
            assert_eq!(status.completed.load(Ordering::Acquire), expected);
            assert_eq!(status.result.load(Ordering::Acquire), S_OK);
        }
        assert_eq!(XDspDeactivate(stream), S_OK);
        assert_eq!(XDspDisconnect(dsp), S_OK);
    }

    #[test]
    fn a_ramp_scales_each_frame_from_begin_to_end() {
        // Two channels, four frames: both samples of frame i alike.
        let mut block = [1f32; 8];
        ramp(&mut block, 4, 2, [1.0, 0.0]);
        assert_eq!(block, [1.0, 1.0, 0.75, 0.75, 0.5, 0.5, 0.25, 0.25]);
        let mut block = [2f32; 4];
        ramp(&mut block, 4, 1, [0.5, 0.5]);
        assert_eq!(block, [1.0; 4]);
        let mut block = [3f32; 4];
        ramp(&mut block, 4, 1, [1.0, 1.0]);
        assert_eq!(block, [3.0; 4]);
    }

    #[test]
    fn the_gain_reads_a_number_or_keeps_the_default() {
        assert_eq!(parse_gain(None), GAIN);
        assert_eq!(parse_gain(Some(" 1.5 ")), 1.5);
        assert_eq!(parse_gain(Some("loud")), GAIN);
        assert_eq!(parse_gain(Some("inf")), GAIN);
        assert_eq!(parse_gain(Some("NaN")), GAIN);
    }
}

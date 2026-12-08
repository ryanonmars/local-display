//! Standalone Windows timing probes. No network connections or screen capture.

use super::{
    Decoder, MediaRuntime, NativeWindow, Receiver, ReceiverError, Renderer, Timing, TimingSummary,
    diagnostics::ProcessUsage,
    renderer::{Surface, create_video_device, video_adapter},
};
use crate::bench_fixture::{self, AccessUnit};
use std::{
    error::Error,
    ffi::OsString,
    fs::File,
    io::Read,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};
use windows::Win32::Graphics::{Direct3D11::*, Dxgi::Common::*};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const USAGE: &str = "usage: windows-probe --bench decode|render|combined WIDTH HEIGHT FPS SECONDS [FIXTURE.h264] [--basic] [--poll-1ms] [--codec-low-latency] [--startup-gap]";
const IDLE_POLL: Duration = Duration::from_millis(8);
const STARTUP_FRAMES: u64 = 13;
const STARTUP_GAP: Duration = Duration::from_secs(8);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Decode,
    Render,
    Combined,
}

struct Options {
    mode: Mode,
    width: u32,
    height: u32,
    fps: u32,
    duration: Duration,
    input: Option<PathBuf>,
    detailed: bool,
    poll_interval: Duration,
    codec_low_latency: bool,
    startup_gap: bool,
}

impl Options {
    fn parse(args: &[OsString]) -> Result<Self> {
        let mut args = args;
        let mut detailed = true;
        let mut codec_low_latency = false;
        let mut startup_gap = false;
        let mut poll_interval = IDLE_POLL;
        while let [rest @ .., flag] = args {
            match flag.to_str() {
                Some("--basic") => detailed = false,
                Some("--poll-1ms") => poll_interval = Duration::from_millis(1),
                Some("--codec-low-latency") => codec_low_latency = true,
                Some("--startup-gap") => startup_gap = true,
                _ => break,
            }
            args = rest;
        }
        let [mode, width, height, fps, seconds, input @ ..] = args else {
            return Err(USAGE.into());
        };
        let mode = match mode.to_str() {
            Some("decode") => Mode::Decode,
            Some("render") => Mode::Render,
            Some("combined") => Mode::Combined,
            _ => return Err(USAGE.into()),
        };
        if mode != Mode::Combined && poll_interval != IDLE_POLL {
            return Err("--poll-1ms only applies to the combined benchmark".into());
        }
        if mode != Mode::Combined && startup_gap {
            return Err("--startup-gap only applies to the combined benchmark".into());
        }
        if mode == Mode::Render && codec_low_latency {
            return Err("--codec-low-latency requires a decoder benchmark".into());
        }
        let input = match (mode, input) {
            (Mode::Render, []) => None,
            (Mode::Decode | Mode::Combined, [path]) => Some(PathBuf::from(path)),
            _ => return Err(USAGE.into()),
        };
        let number =
            |value: &OsString| -> Result<u32> { Ok(value.to_str().ok_or(USAGE)?.parse()?) };
        let (width, height, fps, seconds) = (
            number(width)?,
            number(height)?,
            number(fps)?,
            number(seconds)?,
        );
        if !(2..=4096).contains(&width)
            || !(2..=4096).contains(&height)
            || !width.is_multiple_of(2)
            || !height.is_multiple_of(2)
            || !(1..=120).contains(&fps)
            || !(3..=60).contains(&seconds)
        {
            return Err("use even dimensions up to 4096, 1–120 FPS and 3–60 seconds".into());
        }
        if startup_gap
            && f64::from(seconds)
                < STARTUP_GAP.as_secs_f64() + STARTUP_FRAMES as f64 / f64::from(fps) + 2.
        {
            return Err(
                "increase SECONDS to leave at least two seconds after the startup gap".into(),
            );
        }
        Ok(Self {
            mode,
            width,
            height,
            fps,
            duration: Duration::from_secs(seconds.into()),
            input,
            detailed,
            poll_interval,
            codec_low_latency,
            startup_gap,
        })
    }
}

pub fn run(args: &[OsString]) -> Result<()> {
    let options = Options::parse(args)?;
    println!(
        "Local Display Windows benchmark · {:?} · {}x{} · {} fps · {} s · detailed={}",
        options.mode,
        options.width,
        options.height,
        options.fps,
        options.duration.as_secs(),
        options.detailed
    );
    let frames = options
        .input
        .as_ref()
        .map(|file| -> Result<_> {
            let mut contents = Vec::new();
            File::open(file)?
                .take((bench_fixture::MAX_FIXTURE_BYTES + 1) as u64)
                .read_to_end(&mut contents)?;
            let frames = bench_fixture::parse(&contents)?;
            println!(
                "fixture_frames={} fixture_bytes={}",
                frames.len(),
                contents.len()
            );
            Ok(frames)
        })
        .transpose()?;
    match (options.mode, frames) {
        (Mode::Decode, Some(frames)) => decode(&options, &frames),
        (Mode::Render, None) => render(&options),
        (Mode::Combined, Some(frames)) => combined(&options, &frames),
        _ => Err(USAGE.into()),
    }
}

fn decode(options: &Options, frames: &[AccessUnit]) -> Result<()> {
    let _runtime = MediaRuntime::new()?;
    let (device, _) = create_video_device()?;
    let (_, adapter, gpu) = video_adapter(&device)?;
    let mut decoder = Decoder::new(
        &device,
        adapter,
        options.width,
        options.height,
        options.fps,
        options.codec_low_latency,
    )?;
    decoder.set_detailed_timing(options.detailed);
    print_decoder(&gpu, &decoder);
    println!("source=unpaced, yields when decoder queue is full");
    let mut offered = 0;
    let mut decoded = 0;
    let mut scratch = Vec::new();
    let mut usage = ProcessUsage::new();
    let start = Instant::now();
    while start.elapsed() < options.duration {
        decoder.poll(|_| decoded += 1)?;
        if decoder.benchmark_has_input_space() {
            let keyframe = copy_fixture_frame(frames, offered, &mut scratch);
            decoder.send(&mut scratch, keyframe, offered + 1)?;
            offered += 1;
        } else {
            thread::yield_now();
        }
    }
    let elapsed = start.elapsed().as_secs_f64();
    rate("access_units_offered", offered, elapsed);
    rate("decoded_surfaces", decoded, elapsed);
    print_decode(decoder.take_diagnostics(), elapsed);
    print_process(usage.sample());
    if decoded == 0 {
        return Err("decoder returned zero surfaces during the sample".into());
    }
    Ok(())
}

fn combined(options: &Options, frames: &[AccessUnit]) -> Result<()> {
    let mut receiver = Receiver::with_options(
        options.width,
        options.height,
        options.fps,
        options.detailed,
        options.codec_low_latency,
    )?;
    print_decoder(receiver.gpu_name(), &receiver.decoder);
    println!(
        "source=paced idle_poll_ms={} access_units=in_order",
        options.poll_interval.as_millis()
    );
    let (mut offered, mut decoded, mut accepted, mut dropped) = (0, 0, 0, 0);
    let mut schedule_offset = Duration::ZERO;
    let mut gap_decoded = 0;
    let mut resumed = None;
    let paced_at = |frames| Duration::from_secs_f64(frames as f64 / f64::from(options.fps));
    let mut scratch = Vec::new();
    let mut usage = ProcessUsage::new();
    let mut wake_gaps = Timing::default();
    let mut source_late = Timing::default();
    let mut missed_polls = 0;
    let start = Instant::now();
    let mut previous = start;
    while start.elapsed() < options.duration {
        let now = Instant::now();
        let gap = now - previous;
        missed_polls += u64::from(gap >= IDLE_POLL * 2);
        wake_gaps.note(gap);
        previous = now;
        if !receiver.pump_events() {
            return Err("benchmark window closed".into());
        }
        let scheduled = paced_at(offered) + schedule_offset;
        let actual = start.elapsed();
        let submit = actual >= scheduled && receiver.decoder.benchmark_has_input_space();
        let result = if submit {
            source_late.note(actual - scheduled);
            let keyframe = copy_fixture_frame(frames, offered, &mut scratch);
            offered += 1;
            receiver.decode_and_present(&mut scratch, keyframe, offered)?
        } else {
            let result = receiver.poll_frames()?;
            let until_source = scheduled.saturating_sub(start.elapsed());
            let delay = if until_source.is_zero() {
                options.poll_interval
            } else {
                options.poll_interval.min(until_source)
            };
            thread::sleep(delay);
            result
        };
        if options.startup_gap {
            match (offered, submit) {
                (STARTUP_FRAMES, true) => {
                    schedule_offset =
                        (start.elapsed() + STARTUP_GAP).saturating_sub(paced_at(offered));
                    println!(
                        "startup_gap_started_after_access_units={offered} startup_gap_ms={}",
                        STARTUP_GAP.as_millis()
                    );
                }
                (STARTUP_FRAMES, false) => gap_decoded += result.decoded,
                (frames, true) if frames == STARTUP_FRAMES + 1 => resumed = Some(result),
                _ => {}
            }
        }
        decoded += u64::from(result.decoded);
        accepted += u64::from(result.presented);
        dropped += u64::from(result.dropped);
    }
    let elapsed = start.elapsed().as_secs_f64();
    rate("access_units_offered", offered, elapsed);
    rate("decoded_surfaces", decoded, elapsed);
    rate("dxgi_accepted_frames", accepted, elapsed);
    rate("decoded_surfaces_replaced_before_present", dropped, elapsed);
    println!("poll_gaps_at_least_16_ms={missed_polls}");
    timing("receiver_loop_gap", wake_gaps.finish());
    timing("source_scheduling_delay", source_late.finish());
    if options.startup_gap {
        println!("startup_gap_decoded_surfaces={gap_decoded}");
        if let Some(result) = resumed {
            println!(
                "first_resumed_input_decoded_surfaces={} replaced={} matched_timing_samples={}",
                result.decoded, result.dropped, result.decode_samples
            );
            if result.decode_samples != 0 {
                println!(
                    "first_resumed_input_mean_decoder_turnaround_ms={:.3}",
                    result.decode_ns as f64 / f64::from(result.decode_samples) / 1_000_000.
                );
            }
        } else {
            println!("first_resumed_input_missing=true");
        }
    }
    let (decoder, output, _) = receiver.take_diagnostics();
    print_decode(decoder, elapsed);
    print_present(output);
    print_process(usage.sample());
    if accepted == 0 {
        return Err("DXGI accepted zero decoded surfaces during the sample".into());
    }
    Ok(())
}

fn render(options: &Options) -> Result<()> {
    let mut window = NativeWindow::new(options.width, options.height)?;
    let size = window
        .client_size()?
        .ok_or(ReceiverError::GraphicsUnavailable)?;
    let mut renderer = Renderer::new(
        window.hwnd(),
        size,
        (options.width, options.height),
        options.fps,
    )?;
    renderer.set_detailed_timing(options.detailed);
    let textures = [
        synthetic_texture(&renderer.device, options, 0)?,
        synthetic_texture(&renderer.device, options, 1)?,
    ];
    println!(
        "gpu={:?} source=two preloaded NV12 textures, unpaced",
        renderer.adapter_name
    );
    window.show();
    let mut accepted = 0;
    let mut usage = ProcessUsage::new();
    let start = Instant::now();
    while start.elapsed() < options.duration {
        if !window.pump_events()? {
            return Err("benchmark window closed".into());
        }
        let Some(size) = window.client_size()? else {
            return Err("keep the window visible during the benchmark".into());
        };
        let surface = Surface {
            texture: &textures[accepted as usize % textures.len()],
            subresource: 0,
            color_space: DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
        };
        if renderer.present_surface(surface, accepted, size)? {
            accepted += 1;
        } else {
            thread::yield_now();
        }
        renderer.sample_display();
    }
    let elapsed = start.elapsed().as_secs_f64();
    rate("dxgi_accepted_frames", accepted, elapsed);
    print_present(renderer.take_diagnostics(None));
    print_process(usage.sample());
    if accepted == 0 {
        return Err("DXGI accepted zero synthetic surfaces during the sample".into());
    }
    Ok(())
}

fn synthetic_texture(
    device: &ID3D11Device,
    options: &Options,
    phase: usize,
) -> Result<ID3D11Texture2D> {
    let width = options.width as usize;
    let luma_len = (options.width * options.height) as usize;
    let mut planes = vec![128; luma_len + luma_len / 2];
    let strip = width / 3 + phase * (width / 8);
    for row in planes[..luma_len].chunks_exact_mut(width) {
        row[strip..strip + width / 16].fill(165);
    }
    let description = D3D11_TEXTURE2D_DESC {
        Width: options.width,
        Height: options.height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        ..Default::default()
    };
    let data = D3D11_SUBRESOURCE_DATA {
        pSysMem: planes.as_ptr().cast(),
        SysMemPitch: options.width,
        SysMemSlicePitch: planes.len() as u32,
    };
    let mut texture = None;
    // SAFETY: The initialized NV12 planes and one-subresource descriptor are
    // valid for the duration of CreateTexture2D, which copies the upload.
    unsafe {
        device.CreateTexture2D(&description, Some(&data), Some(&mut texture))?;
    }
    texture.ok_or_else(|| ReceiverError::GraphicsUnavailable.into())
}

fn copy_fixture_frame(frames: &[AccessUnit], index: u64, scratch: &mut Vec<u8>) -> bool {
    let frame = &frames[index as usize % frames.len()];
    scratch.clear();
    scratch.extend_from_slice(&frame.avcc);
    frame.keyframe
}

fn print_decoder(gpu: &str, decoder: &Decoder) {
    println!(
        "gpu={gpu:?} decoder={:?} asynchronous={} low_latency_requested={}",
        decoder.name.as_deref(),
        decoder.is_asynchronous(),
        decoder.low_latency_requested
    );
    println!("inbox_codec_low_latency={:?}", decoder.codec_low_latency);
}

fn rate(label: &str, frames: u64, elapsed: f64) {
    println!(
        "{label}={frames} {label}_per_second={:.2} sample_seconds={elapsed:.3}",
        frames as f64 / elapsed
    );
}

fn print_decode(report: super::DecoderReport, elapsed: f64) {
    rate("decoder_submissions", report.submitted, elapsed);
    println!(
        "decoder_pending_peak={} decoder_in_flight_peak={} decoder_queue_peak={} decoder_unmatched={}",
        report.pending_high_water,
        report.inflight_high_water,
        report.queue_high_water,
        report.unmatched
    );
    timing("decoder_prepare", report.preparation);
    timing("decoder_pending", report.pending_wait);
    timing("process_input_call", report.process_input);
    timing("input_accept_to_output", report.decoder_wait);
    timing("process_output_call", report.process_output);
}

fn print_present(report: super::PresentationReport) {
    timing("video_processor_cpu_call", report.gpu_blt_call);
    timing("present_call", report.present_call);
    timing(
        "decode_complete_to_present_accept",
        report.decode_to_present_submit,
    );
    println!(
        "dxgi_busy_retries={} dxgi_occluded_retries={} dxgi_observed_updates={:?} dxgi_observed_id_gaps={}",
        report.busy, report.occluded, report.observed_updates, report.presentation_id_gaps
    );
}

fn print_process(report: super::ProcessReport) {
    println!(
        "process_cpu_one_core_millipercent={:?} process_resident_bytes={:?}",
        report.cpu_one_core_millipercent, report.resident_bytes
    );
}

fn timing(label: &str, sample: Option<TimingSummary>) {
    if let Some(sample) = sample {
        println!(
            "{label}_ms_median={:.3} {label}_ms_p95={:.3} {label}_ms_max={:.3}",
            sample.median_ms, sample.p95_ms, sample.max_ms
        );
    }
}

# Sustained Apple photo batches

English | [简体中文](apple-batch-thermal.md)

The acceptance target for a mobile backend is a 20-minute batch below serious thermal pressure, at least 25% less energy per validated photo, and at least the reference's steady-state throughput. The exact-output gate comes first. Each photo goes through its current source-dependent inference and native validation. Compare complete output bytes against the reference on the same OS and device.

## Eliminate repeated work

Portrait passes the original validated L8 Vision sidecars to Core Image. Rust reads the person mask for the foreground test. The remaining masks go straight from their own Vision output to the existing Core Image render, with their original geometry, orientation and sampling.

Styles infers all Texture masks for each photo. Identical rasters of the same geometry in that photo share a checked ImageIO encode. Rust verifies each role's raw mask and publishes the separate resources and instance references. The photo's decoded source, geometry, inference and final native readback remain the source of the result.

Ordinary photo batch planning reserves output paths without reading each source file in full. Routes that need source inspection for format selection, categorization or checkpoint reuse retain it.

Use `performance.yml` in paired mode to compare release builds on the same Mac. Record wall time, summed user and system CPU seconds, native work counts and peak RSS. The Texture counter gives mask roles and distinct encodes. The Portrait counters give Vision bytes, Rust reads, and Rust copies. CPU seconds omit the work of the GPU and Neural Engine and vary with hardware and scheduling. Compare the counts under the same inputs. The 100× total-work target requires accelerator evidence as well as CPU measurement.

## Admit one photo at a time

```bash
xdremux batch --input-dir ./photos --output-dir ./portrait \
  --apple-portrait --thermal-aware --json
```

The opt-in macOS batch observes `ProcessInfo.thermalState` and Low Power Mode before admitting another photo. Every admitted photo uses the full conversion and atomic publication. The batch keeps completed outputs when it stops admission. The observer uses one lightweight adapter session for the batch, and each photo uses its own conversion session.

| Signal | Admission policy |
| --- | --- |
| Nominal | Start as soon as the previous photo finishes. |
| Fair or Low Power Mode | Allow at least one previous photo's processing time for idle time before the next start. |
| Serious | Defer new photos. Resume after ten seconds of sampled nominal pressure. |
| Critical | End admission for the current batch. |

An admitted conversion runs to completion. The macOS caller checks once a second or sooner during a wait and reports pending items if a wait exceeds 120 seconds. The idle and recovery times are starting values for the device experiment. A mobile host can drive the Rust policy with foreground notifications and stop admission when its task expires. [Apple power and thermal notifications](https://developer.apple.com/documentation/xcode/responding-to-power-notifications)

## Measure on the phone

1. Establish exact backend parity first. The complete current producer requires the macOS adapter and its Vision and CMImaging primitives. A phone host needs equivalents for those primitives, in-process execution, independent native validation, and the same output contract. The policy builds for the iOS ARM64 target independently of the producer. App Store distribution requires public APIs. [App Review Guidelines §2.5.1](https://developer.apple.com/app-store/review/guidelines/#software-requirements)
2. Use the same iPhone, OS build, ordered input list, initial thermal state, ambient temperature, case, brightness, radio settings and charge range for both arms. Use unplugged runs for battery measurements. Alternate the order across repeats and return to the starting thermal state before the next run.
3. Trace each photo's admission, inference, encode, validation and publication. Record thermal-state changes, CPU time, memory, and GPU and Neural Engine activity where available. Use wireless profiling or on-device recording while unplugged. Integrate the Power Profiler system battery fraction per hour over each run, including idle intervals. App power-impact lanes help attribute activity to a subsystem. [Apple Power Profiler](https://developer.apple.com/documentation/xcode/measuring-your-app-s-power-use-with-power-profiler)
4. Compare the reference using one worker, the optimized producer with one worker, and the optimized producer with thermal admission. Count validated photos over elapsed time, including pauses. Report throughput over the last ten minutes, p95 from admission to publication, peak memory, time spent at each thermal state, and energy per validated photo. The target for p95 is to stay at or below the reference. Compare foreground runs first. If an iOS host later continues user-initiated work in the background, validate expiration, resumable publication, and availability of background GPU access on the specific device. [Apple long-running tasks](https://developer.apple.com/documentation/backgroundtasks/performing-long-running-tasks-on-ios-and-ipados)

The macOS native benchmarks establish complete output equivalence on the tested inputs. Device traces establish sustained temperature behavior and energy use.

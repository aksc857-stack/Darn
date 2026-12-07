# House-v19 captures

1. Use PowerShell 7.4 or later from the Darner checkout. Set `$rig` to the directory that holds the `seed/7952987A` save, the Streamline development DLLs, the Agility SDK, and `cache-pr589/pipelines/known-pipelines.bin` from the game.

2. Run [the capture harness](../scripts/capture-house-v19.ps1) for Ray Reconstruction and Super Resolution on the same GPU. The controller aligns to 99.25° and pans by −6°. [The sequence validator](../scripts/check-rr-sequence.ps1) checks the camera and guide data. [The contact sheet script](../scripts/compare-house-v19.ps1) combines the screenshots.

   ```powershell
   cargo build --locked --profile fast -p darner --features diagnostics
   $game = (Resolve-Path '..\Game').Path
   $rig = (Resolve-Path "$game\.tmp\rr-benchmark-bc729511").Path
   $out = (New-Item -ItemType Directory -Force "$game\.tmp\rr-house-check").FullName
   $bin = (New-Item -ItemType Directory -Force "$out\bin").FullName
   Copy-Item '.\target\fast\darner.exe' "$bin\darner.exe" -Force
   if (!(Test-Path "$bin\D3D12")) { Copy-Item "$rig\D3D12" $bin -Recurse }
   $common = @{
       Exe = "$bin\darner.exe"
       UseExeInPlace = $true
       GameExe = "$game\game_scarlett_master.exe"
       SaveSeed = "$rig\seed"
       RetailSdk = "$rig\nvidia\Streamline\bin\x64"
       DevelopmentSdk = "$rig\sdk-debug-2.14.16\streamline-development-bin"
       AgilitySdk = "$rig\D3D12"
       WorkingDirectory = $rig
       Cache = "$rig\cache-pr589"
       ArtifactRoot = $out
       Sequence = $true
       SequenceCrop = 1440,180,480,410
   }

   & .\scripts\capture-house-v19.ps1 @common -Label house-rr -Warm
   & .\scripts\capture-house-v19.ps1 @common -Label house-sr -Setting 'DARNER_RR=0','DARNER_TITLE_DENOISERS=1'
   $rr = (Get-ChildItem $out -Directory -Filter 'house-rr-*' | Sort-Object Name -Descending | Select-Object -First 1).FullName
   $sr = (Get-ChildItem $out -Directory -Filter 'house-sr-*' | Sort-Object Name -Descending | Select-Object -First 1).FullName
   & .\scripts\check-rr-sequence.ps1 -Run $rr -SuperResolutionControl $sr -RequireCandidatePose -CommonCrop 1440,180,480,410
   & .\scripts\compare-house-v19.ps1 -Run $rr,$sr -Output "$out\contacts"
   ```

3. Use Python with NumPy and Pillow. Run [the window comparison](../scripts/check-house-window.py) to measure the reflected pole and adjacent mullion at matching poses and angular steps.

   ```powershell
   python .\scripts\check-house-window.py --baseline $sr --candidate $rr --output "$out\window"
   ```

   Open `window.png` and `window.webp` for native-pixel comparisons. Read `window.json` for at least six matched turn pairs, their input and output widths, and their width changes. An RR broadening regression requires a wider median output, a median increase of at least 4 native pixels in output-minus-input width, and an increase of more than 2 pixels in at least 70% of pairs. The report lists output width changes separately.

   Capture the house window at two points in the turn and one point at rest. The diagnostic reads the active reflection quality from the title settings manager.

   ```powershell
   & .\scripts\capture-house-v19.ps1 @common -Label quality-low -Watch -ReflectionStageOffsets 49,54,82 -Setting 'DARNER_DIAG_REFLECTION_QUALITY=low'
   & .\scripts\capture-house-v19.ps1 @common -Label quality-ultra -Watch -ReflectionStageOffsets 49,54,82 -Setting 'DARNER_DIAG_REFLECTION_QUALITY=ultra'
   & .\scripts\capture-house-v19.ps1 @common -Label full-grid -Watch -FullReflectionGrid -ReflectionStageOffsets 54,79,86 -Setting 'DARNER_DIAG_REFLECTION_QUALITY=low'
   ```

   A stage request can use an opaque stage at the next two physical presents if its requested present has no capture. The stage log records the requested and actual present. Match each `reflection-<present>-*` file to the actual `present` in the sequence frame log. Compare the shader hash, resource serial, texture size, and camera pose. Stage files contain the sequence crop at the physical resolution of each texture.

   For normal play, use `--set DARNER_RR=1 --set DARNER_RR_FULL_GRID=1` to trace reflections at the DLSS input size. Add `--set DARNER_RR_OPAQUE_SSR=0` to disable opaque screen-space reflections. Check the replay operations for opaque prepass `fd8393c7f4e0e3da` and the stage log for a nonzero opaque ray queue.

   For a sparse opaque hardware comparison, use the same camera pose and reflection settings.

   ```powershell
   & .\scripts\capture-house-v19.ps1 @common -Label tile-quarter -Watch -FullReflectionGrid -ReflectionStageOffsets 54,79,86 -Setting 'DARNER_DIAG_REFLECTION_QUALITY=low','DARNER_RR_HW_SAMPLE_RATE=quarter','DARNER_DIAG_HW_SAMPLE_PATTERN=tile'
   ```

   Set `DARNER_RR_HW_SAMPLE_RATE=half` to select two diagonal texels per tile. Set `DARNER_RR_HW_SAMPLE_RATE=adaptive` to select quarter sampling at rest and retain the title's ray rate during camera motion.

   Use `DARNER_RR_FILLED_HIT=0` for the sparse full-grid control with direct ray distances. Use `DARNER_RR_FILLED_HIT=1` to compare full-rate runs with title-filled distances.

   [The stage checker](../scripts/check-reflection-stages.py) records texture sizes and ray queue counts. It measures the two pole edges and labels presents with multiple DLSS evaluations.

   ```powershell
   $low = (Get-ChildItem $out -Directory -Filter 'quality-low-*' | Sort-Object Name -Descending | Select-Object -First 1).FullName
   python .\scripts\check-reflection-stages.py --run $low --output "$out\quality-low-stages"
   ```

   For a ray budget, pass `--budget-reference`, `--budget-presents REFERENCE CANDIDATE` with actual present IDs, and `--ray-ratio MIN MAX`. Use `--allow-rest-queue-join` if the queue present has multiple evaluations or has evaluations at both adjacent presents. The checker verifies the queue bytes and grid sizes at the actual present. It requires the eligible settled poses to agree within 0.005° and 0.001 world units. The report lists each pose used for the queue check.

   For a unique evaluation, `opaque_resolve_change` compares the opaque resolve input with decoded RGB9E5 output in the tracked pole crop. It counts supported pixels, counts changes larger than one packed step, and reports median and p90 relative luma change.

   The pole fixture uses 1920×1080 input and 3840×2160 output near yaw 93.3°–95.35°. Pairs must agree within 0.10° of view direction, 0.03 world units of position, and 0.08° per frame of angular step. The checker reports separate widths at matched starts near yaw 99.45° and for distinct pairs after the turn. Camera replay controls the pose. Scene lighting and reflection input can vary between runs.

   For runs with `DARNER_RR_HIT=1`, the checker tracks a 12×56 render-pixel strip on the reflected pole during the turn and at settle. The JSON reports material guides, finite surface distances, environment sentinels, zero-distance rays, and missing capture files separately. The coverage applies to the tracked glass strip.

   Compare the horizontal motion of the reflected pole and the window mullion with the scene motion vectors.

   ```powershell
   python .\scripts\check-house-window.py --scene-motion $rr --output "$out\scene-motion"
   ```

   The checker uses the logged Streamline scale and reports signed displacement in output pixels per evaluation. It requires five consecutive moving pairs and checks the vector sign and scale against the mullion. The pole residual measures the tracked image feature against scene motion.

   Export one run as an output loop, an input and output loop, and PNG stills. Both loops play the capture at 25 frames per second.

   ```powershell
   python .\scripts\check-house-window.py --single-run $sr --output "$out\sr-window"
   python .\scripts\check-house-window.py --single-run $rr --output "$out\rr-window"
   ```

   Export 90 evaluations from each run in independent capture order. The WebP plays at 25 frames per second and labels the actual evaluation and yaw in each view.

   ```powershell
   python .\scripts\check-house-window.py --baseline $sr --candidate $rr --baseline-label 'Stock SR' --candidate-label 'Full-grid RR' --independent-replay --output "$out\sr-rr-replay"
   ```

4. Compare the shaded facade, trim and pavement in the settled photographs. The checker divides their linear luminance by the lit foliage reference for each run.

   ```powershell
   python .\scripts\check-house-window.py --baseline $sr --candidate $rr --probe-gi --output "$out\probe-lighting"
   ```

   `probe-lighting.png` shows the four regions. `probe-lighting.json` gives the normalized medians and the fraction of extra dark pixels.

5. Measure the same camera sweep and settled hold without screenshot or texture capture. Use the same display mode, cache, save seed, and CPU limit for both runs.

   ```powershell
   $bench = $common.Clone()
   $bench.Sequence = $false
   & .\scripts\capture-house-v19.ps1 @bench -Label bench-half -BenchmarkSeconds 16
   & .\scripts\capture-house-v19.ps1 @bench -Label bench-full -FullReflectionGrid -BenchmarkSeconds 16
   $half = (Get-ChildItem $out -Directory -Filter 'bench-half-*' | Sort-Object Name -Descending | Select-Object -First 1).FullName
   $full = (Get-ChildItem $out -Directory -Filter 'bench-full-*' | Sort-Object Name -Descending | Select-Object -First 1).FullName
   python .\scripts\check-house-benchmark.py --run $half $full --output "$out\reflection-benchmark.json"
   ```

   [The benchmark checker](../scripts/check-house-benchmark.py) reports host present p50 and p95, Darner CPU seconds, and GPU list time. The sweep includes final camera settling. GPU list times can overlap across queues.

`-DebugViews` selects the Streamline development DLLs. With the Darner window selected, the harness sends Ctrl+Alt+F11 once for fullscreen, then Ctrl+Alt+F12 for each guide. Add `-DebugFocus` to request focus. If Windows keeps another window selected, click the Darner title bar within 180 seconds. Use `DARNER_RR_HIT=0` with `-MaterialGuidesOnly` for a control with the hit guide disabled.

Use `-LegacyTape` with a historic build or a timed input tape.

Use `-Watch` to display the replay on the active monitor. The harness closes the game after it saves and checks the final capture.

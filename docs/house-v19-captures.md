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

   The pole fixture uses 1920×1080 input and 3840×2160 output near yaw 93.3°–95.35°. Pairs must agree within 0.10° of view direction, 0.03 world units of position, and 0.08° per frame of angular step. The checker reports separate widths at matched starts near yaw 99.45° and for distinct pairs after the turn. Camera replay controls the pose. Scene lighting and reflection input can vary between runs.

   For runs with `DARNER_RR_HIT=1`, the checker tracks a 12×56 render-pixel strip on the reflected pole during the turn and at settle. The JSON reports material guides, finite surface distances, environment sentinels, zero-distance rays, and missing capture files separately. The coverage applies to the tracked glass strip.

   Export one run as an output loop, an input and output loop, and PNG stills. Both loops play the capture at 25 frames per second.

   ```powershell
   python .\scripts\check-house-window.py --single-run $sr --output "$out\sr-window"
   python .\scripts\check-house-window.py --single-run $rr --output "$out\rr-window"
   ```

4. Compare the shaded facade, trim and pavement in the settled photographs. The checker divides their linear luminance by the lit foliage reference for each run.

   ```powershell
   python .\scripts\check-house-window.py --baseline $sr --candidate $rr --probe-gi --output "$out\probe-lighting"
   ```

   `probe-lighting.png` shows the four regions. `probe-lighting.json` gives the normalized medians and the fraction of extra dark pixels.

`-DebugViews` selects the Streamline development DLLs. With the Darner window selected, the harness sends Ctrl+Alt+F11 once for fullscreen, then Ctrl+Alt+F12 for each guide. Add `-DebugFocus` to request focus. If Windows keeps another window selected, click the Darner title bar within 180 seconds. Use `DARNER_RR_HIT=0` with `-MaterialGuidesOnly` for a control with the hit guide disabled.

Use `-LegacyTape` with a historic build or a timed input tape.

Use `-Watch` to display the replay on the active monitor. Darner holds the final house view for 60 seconds.

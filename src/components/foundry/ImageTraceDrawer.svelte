<script>
  import { onDestroy, onMount } from "svelte";
  import { listen } from "@tauri-apps/api/event";
  import {
    ImagePlus,
    Upload,
    Scan,
    Spline,
    Grid3x3,
    ChevronDown,
    ChevronRight,
    PenTool,
    Feather,
    X,
    Trash,
    Sparkles,
    Download,
    Square,
    Check,
    WandSparkles,
    RefreshCw,
  } from "@lucide/svelte";
  import { invokeCmd } from "../../lib/fonts.svelte.js";
  import { inTauri } from "../../lib/settings.svelte.js";

  let {
    upm = 1000,
    busy = false,
    onTraceSingle = null,
    onTraceSheet = null,
    onApplyOutlineStroke = null,
    onApplyCalligraphy = null,
    onApplySmartContours = null,
    onSendToVecGlypher = null,
    onclose = null,
  } = $props();

  const ACCEPTED_EXT = /\.(png|jpe?g|bmp|webp)$/i;

  let fileInput = $state(null);
  let dragOver = $state(false);
  let fileName = $state("");
  let imageBytes = $state(null);
  let previewUrl = $state("");
  let fileError = $state("");

  // Trace options
  let mode = $state("outline"); // "outline" | "centerline"
  let threshold = $state(140);
  let simplifyTol = $state(2.0);
  let smoothCorners = $state(true);
  let invert = $state(false);

  // Batch sheet slicer
  let sheetOpen = $state(false);
  let cols = $state(6);
  let rows = $state(5);
  let chars = $state("ABCDEFGHIJKLMNOPQRSTUVWXYZ");

  // Skeleton & calligraphic stroke expansion
  let strokeWidth = $state(32);
  let roundCaps = $state(true);
  let nibSize = $state(44);
  let nibAngle = $state(35);
  let nibRoundness = $state(0.35);

  function revokePreview() {
    if (previewUrl) {
      URL.revokeObjectURL(previewUrl);
      previewUrl = "";
    }
  }

  // Tracer engine: "bitmap" | "ai_svg"
  let tracerEngine = $state("bitmap");
  let svgPreset = $state("exact");
  let stripBg = $state(true);
  let gentleAntiLoop = $state(false);
  let svgStatus = $state(null);
  let checkingSvg = $state(false);
  let pullingSvg = $state(false);
  let pullProgress = $state(null);
  let smartTracing = $state(false);
  let smartResult = $state(null);
  let smartError = $state("");
  let liveTokens = $state(0);
  let liveTokPerSec = $state(0);
  let liveStage = $state("");
  let liveSvgBlobUrl = $state("");
  let unlistenPull = null;
  let unlistenSvgProgress = null;

  function revokeSvgBlob() {
    if (liveSvgBlobUrl) {
      URL.revokeObjectURL(liveSvgBlobUrl);
      liveSvgBlobUrl = "";
    }
  }

  function setLiveSvgPreview(svgText) {
    revokeSvgBlob();
    if (svgText && svgText.includes("<svg")) {
      const blob = new Blob([svgText], { type: "image/svg+xml" });
      liveSvgBlobUrl = URL.createObjectURL(blob);
    }
  }

  onMount(async () => {
    if (!inTauri) return;
    unlistenPull = await listen("ai-pull-progress", (e) => {
      if (!pullingSvg) return;
      pullProgress = e.payload;
      if (e.payload?.done) {
        pullingSvg = false;
      }
    });
    unlistenSvgProgress = await listen("svg-trace-progress", (e) => {
      if (!smartTracing) return;
      const p = e.payload;
      liveStage = p?.stage ?? "";
      liveTokens = Number(p?.tokens ?? 0);
      liveTokPerSec = Number(p?.tok_per_s ?? 0);
      if (p?.partial_svg) {
        setLiveSvgPreview(p.partial_svg);
      }
    });
    await refreshSvgBackend();
  });

  onDestroy(() => {
    revokePreview();
    revokeSvgBlob();
    unlistenPull?.();
    unlistenSvgProgress?.();
  });

  async function refreshSvgBackend() {
    if (!inTauri || checkingSvg) return;
    checkingSvg = true;
    try {
      svgStatus = await invokeCmd("foundry_ai_check_svg_backend");
    } catch (e) {
      smartError = String(e);
    } finally {
      checkingSvg = false;
    }
  }

  async function downloadSvgModel() {
    if (!inTauri || pullingSvg) return;
    pullingSvg = true;
    smartError = "";
    pullProgress = { status: "Starting Unlimited-SVG download…", percent: 0, done: false };
    try {
      svgStatus = await invokeCmd("foundry_ai_pull_svg_model");
    } catch (e) {
      smartError = String(e);
    } finally {
      pullingSvg = false;
    }
  }

  async function cancelSvgDownload() {
    if (!inTauri || !pullingSvg) return;
    try {
      await invokeCmd("foundry_ai_cancel_pull");
    } finally {
      pullingSvg = false;
    }
  }

  async function runAiSmartTrace() {
    if (!inTauri || smartTracing || !imageBytes?.length) return;
    smartTracing = true;
    smartError = "";
    smartResult = null;
    liveTokens = 0;
    liveTokPerSec = 0;
    liveStage = "prepare";
    revokeSvgBlob();
    try {
      const res = await invokeCmd("foundry_ai_vectorize_image", {
        imageBytes,
        preset: svgPreset,
        seed: 0,
        upm: Number(upm) || 1000,
        stripBg,
        gentleAntiLoop,
        keepCanvas: false,
        endpointOverride: null,
      });
      smartResult = res;
      if (res?.svg) setLiveSvgPreview(res.svg);
      liveTokens = Number(res?.tokens ?? liveTokens);
      liveTokPerSec = Number(res?.decode_tok_s ?? liveTokPerSec);
    } catch (e) {
      smartError = String(e);
    } finally {
      smartTracing = false;
    }
  }

  async function cancelSmartTrace() {
    if (!inTauri || !smartTracing) return;
    await invokeCmd("foundry_ai_cancel_batch").catch(() => {});
  }

  async function applySmartContours() {
    if (!smartResult?.contours?.length || !onApplySmartContours) return;
    await onApplySmartContours(smartResult.contours);
  }

  async function sendSmartToVecGlypher() {
    if (!smartResult?.contours?.length || !onSendToVecGlypher) return;
    await onSendToVecGlypher(smartResult.contours);
  }

  function formatBytes(len) {
    if (!len) return "0 B";
    if (len < 1024) return `${len} B`;
    if (len < 1024 * 1024) return `${(len / 1024).toFixed(1)} KB`;
    return `${(len / (1024 * 1024)).toFixed(2)} MB`;
  }

  async function loadImageFile(file) {
    if (!file) return;
    if (!file.type.startsWith("image/") && !ACCEPTED_EXT.test(file.name)) {
      fileError = "Unsupported file. Use PNG, JPG, BMP, or WebP.";
      return;
    }
    fileError = "";
    const bytes = Array.from(new Uint8Array(await file.arrayBuffer()));
    revokePreview();
    previewUrl = URL.createObjectURL(file);
    fileName = file.name;
    imageBytes = bytes;
  }

  function handleFileChange(e) {
    const file = e.currentTarget?.files?.[0];
    if (file) loadImageFile(file);
  }

  function handleDrop(e) {
    e.preventDefault();
    dragOver = false;
    const file = e.dataTransfer?.files?.[0];
    if (file) loadImageFile(file);
  }

  function handleDragOver(e) {
    e.preventDefault();
    dragOver = true;
  }

  function openFilePicker() {
    if (busy) return;
    fileInput?.click();
  }

  function clearImage() {
    revokePreview();
    fileName = "";
    imageBytes = null;
    fileError = "";
    if (fileInput) fileInput.value = "";
  }

  function buildTraceOpts() {
    return {
      mode,
      threshold: Number(threshold),
      smooth_corners: smoothCorners,
      simplify_tol: Number(simplifyTol),
      stroke_width: Number(strokeWidth),
      invert,
      upm: Number(upm) || 1000,
    };
  }

  async function handleTraceSingle() {
    if (busy || !imageBytes?.length || !onTraceSingle) return;
    await onTraceSingle(imageBytes, buildTraceOpts());
  }

  async function handleTraceSheet() {
    if (busy || !imageBytes?.length || !chars.length || !onTraceSheet) return;
    const c = Math.max(1, Math.round(Number(cols) || 6));
    const r = Math.max(1, Math.round(Number(rows) || 5));
    await onTraceSheet(imageBytes, c, r, chars, buildTraceOpts());
  }

  async function handleOutlineStroke() {
    if (busy || !onApplyOutlineStroke) return;
    await onApplyOutlineStroke(Number(strokeWidth), roundCaps);
  }

  async function handleCalligraphy() {
    if (busy || !onApplyCalligraphy) return;
    await onApplyCalligraphy(Number(nibSize), Number(nibAngle), Number(nibRoundness));
  }
</script>

<div class="trace-drawer">
  <div class="drawer-head">
    <div class="drawer-title">
      <Scan size={13} />
      <span class="label">Image Trace &amp; Calligraphic Skeleton</span>
    </div>
    {#if onclose}
      <button type="button" class="mini" title="Close" aria-label="Close trace drawer" onclick={onclose}>
        <X size={12} />
      </button>
    {/if}
  </div>

  <!-- Upload / Dropzone + Mode & Trace Sliders -->
  <div class="trace-grid">
    <div class="drop-col">
      <input
        bind:this={fileInput}
        type="file"
        accept=".png,.jpg,.jpeg,.bmp,.webp,image/*"
        class="sr-input"
        onchange={handleFileChange}
      />

      {#if previewUrl && imageBytes}
        <div
          class="preview-card"
          class:drag-over={dragOver}
          ondragover={handleDragOver}
          ondragleave={() => (dragOver = false)}
          ondrop={handleDrop}
          role="region"
          aria-label="Loaded trace image"
        >
          <img src={previewUrl} alt={fileName} class="thumb" />
          <div class="file-meta">
            <span class="file-name" title={fileName}>{fileName}</span>
            <span class="file-size num">{formatBytes(imageBytes.length)} · {imageBytes.length.toLocaleString()} B</span>
            <div class="file-actions">
              <button type="button" class="btn-inline" disabled={busy} onclick={openFilePicker}>
                <Upload size={11} />Replace
              </button>
              <button
                type="button"
                class="mini"
                title="Clear image"
                aria-label="Clear image"
                disabled={busy}
                onclick={clearImage}
              >
                <Trash size={11} />
              </button>
            </div>
          </div>
        </div>
      {:else}
        <div
          class="dropzone"
          class:drag-over={dragOver}
          role="button"
          tabindex="0"
          ondragover={handleDragOver}
          ondragleave={() => (dragOver = false)}
          ondrop={handleDrop}
          onclick={openFilePicker}
          onkeydown={(e) => (e.key === "Enter" || e.key === " ") && (e.preventDefault(), openFilePicker())}
        >
          <ImagePlus size={18} />
          <span class="drop-main">Drop image or click to browse</span>
          <span class="drop-sub">PNG · JPG · BMP · WebP</span>
        </div>
      {/if}

      {#if fileError}
        <div class="file-err">{fileError}</div>
      {/if}
    </div>

    <div class="opts-col">
      <div class="mode-row">
        <span class="opt-lbl">Tracer Engine</span>
        <div class="mode-switch" role="radiogroup" aria-label="Tracer engine">
          <button
            type="button"
            class="mode-btn"
            class:active={tracerEngine === "bitmap"}
            role="radio"
            aria-checked={tracerEngine === "bitmap"}
            onclick={() => (tracerEngine = "bitmap")}
          >
            <Scan size={11} />Fast Bitmap (Rust)
          </button>
          <button
            type="button"
            class="mode-btn"
            class:active={tracerEngine === "ai_svg"}
            role="radio"
            aria-checked={tracerEngine === "ai_svg"}
            onclick={() => {
              tracerEngine = "ai_svg";
              if (!svgStatus) refreshSvgBackend();
            }}
          >
            <Sparkles size={11} />AI Smart Trace (Unlimited-SVG)
          </button>
        </div>
      </div>

      {#if tracerEngine === "bitmap"}
      <div class="mode-row">
        <span class="opt-lbl">Trace Mode</span>
        <div class="mode-switch" role="radiogroup" aria-label="Trace mode">
          <button
            type="button"
            class="mode-btn"
            class:active={mode === "outline"}
            role="radio"
            aria-checked={mode === "outline"}
            onclick={() => (mode = "outline")}
          >
            <Scan size={11} />Outline / Logo Scan
          </button>
          <button
            type="button"
            class="mode-btn"
            class:active={mode === "centerline"}
            role="radio"
            aria-checked={mode === "centerline"}
            onclick={() => (mode = "centerline")}
          >
            <Spline size={11} />Centerline Skeleton
          </button>
        </div>
      </div>

      <div class="slider-grid">
        <label class="slider-row">
          <span class="s-lbl">Threshold</span>
          <input type="range" min="10" max="245" step="1" bind:value={threshold} />
          <span class="s-val num">{threshold}</span>
        </label>
        <label class="slider-row">
          <span class="s-lbl">Simplify</span>
          <input type="range" min="0.5" max="8.0" step="0.5" bind:value={simplifyTol} />
          <span class="s-val num">{simplifyTol.toFixed(1)}</span>
        </label>
      </div>

      <div class="checks-action-row">
        <div class="check-group">
          <label class="toggle-chip" class:on={smoothCorners}>
            <input type="checkbox" bind:checked={smoothCorners} />
            <span>Smooth Corners</span>
          </label>
          <label class="toggle-chip" class:on={invert}>
            <input type="checkbox" bind:checked={invert} />
            <span>Invert</span>
          </label>
        </div>

        <button
          type="button"
          class="btn-inline accent primary-trace"
          disabled={busy || !imageBytes?.length}
          onclick={handleTraceSingle}
        >
          <Scan size={12} />Trace Into Active Glyph
        </button>
      </div>
      {:else}
        <div class="svg-ai-panel">
          <div class="svg-status-row">
            <span class="svg-pill" class:ready={svgStatus?.ready}>
              {#if svgStatus?.active_source === "llama-swap"}
                llama-swap connected
              {:else if svgStatus?.active_source === "builtin"}
                Built-in ready ({svgStatus.selected_quant})
              {:else}
                Model not downloaded
              {/if}
            </span>
            <button type="button" class="mini" title="Refresh SVG backend" onclick={refreshSvgBackend} disabled={checkingSvg}>
              <RefreshCw size={11} />
            </button>
            {#if !svgStatus?.ready && !pullingSvg}
              <button type="button" class="btn-inline accent" onclick={downloadSvgModel} disabled={!inTauri}>
                <Download size={11} />Download (~{((svgStatus?.approx_download_bytes ?? 4300000000) / (1024 ** 3)).toFixed(1)} GB)
              </button>
            {:else if pullingSvg}
              <button type="button" class="btn-inline" onclick={cancelSvgDownload}>
                <Square size={10} />Cancel ({Math.round(pullProgress?.percent ?? 0)}%)
              </button>
            {/if}
          </div>

          {#if pullingSvg && pullProgress}
            <div class="svg-pull-hint num">{pullProgress.status} ({Math.round(pullProgress.percent ?? 0)}%)</div>
          {/if}

          <div class="mode-row">
            <span class="opt-lbl">Preset</span>
            <div class="mode-switch">
              <button type="button" class="mode-btn" class:active={svgPreset === "exact"} onclick={() => (svgPreset = "exact")}>Exact</button>
              <button type="button" class="mode-btn" class:active={svgPreset === "drawing"} onclick={() => (svgPreset = "drawing")}>Drawing</button>
              <button type="button" class="mode-btn" class:active={svgPreset === "photo"} onclick={() => (svgPreset = "photo")}>Photo</button>
            </div>
          </div>

          <div class="checks-action-row">
            <div class="check-group">
              <label class="toggle-chip" class:on={stripBg}>
                <input type="checkbox" bind:checked={stripBg} />
                <span>Strip Background</span>
              </label>
              <label class="toggle-chip" class:on={gentleAntiLoop}>
                <input type="checkbox" bind:checked={gentleAntiLoop} />
                <span>Anti-Loop (1.02)</span>
              </label>
            </div>

            {#if smartTracing}
              <button type="button" class="btn-inline" onclick={cancelSmartTrace}>
                <Square size={11} />Cancel ({liveTokens} tok)
              </button>
            {:else}
              <button
                type="button"
                class="btn-inline accent primary-trace"
                disabled={busy || !imageBytes?.length || !svgStatus?.ready}
                onclick={runAiSmartTrace}
              >
                <Sparkles size={12} />Run Smart Trace
              </button>
            {/if}
          </div>

          {#if liveSvgBlobUrl || smartTracing || smartError}
            <div class="svg-live-box">
              {#if liveSvgBlobUrl}
                <img src={liveSvgBlobUrl} alt="Live SVG preview" class="svg-live-img" />
              {/if}
              <div class="svg-live-meta">
                {#if smartTracing}
                  <span class="num">{liveStage}: {liveTokens} tokens ({liveTokPerSec.toFixed(1)} tok/s)</span>
                {:else if smartResult}
                  <span class="num">{smartResult.contours?.length ?? 0} contours · {smartResult.tokens} tok ({smartResult.decode_tok_s.toFixed(1)} tok/s)</span>
                  <div class="svg-apply-actions">
                    <button type="button" class="btn-inline accent" disabled={!smartResult.contours?.length} onclick={applySmartContours}>
                      <Check size={11} />Apply to Glyph
                    </button>
                    <button type="button" class="btn-inline" disabled={!smartResult.contours?.length} onclick={sendSmartToVecGlypher}>
                      <WandSparkles size={11} />Send as VecGlypher Exemplar
                    </button>
                  </div>
                {/if}
                {#if smartResult?.warnings?.length}
                  <div class="file-err">{smartResult.warnings.join(" · ")}</div>
                {/if}
                {#if smartError}
                  <div class="file-err">{smartError}</div>
                {/if}
              </div>
            </div>
          {/if}
        </div>
      {/if}
    </div>
  </div>

  <!-- Collapsible Glyph Sheet Batch Slicer -->
  <div class="sub-section">
    <button
      type="button"
      class="collapse-head"
      aria-expanded={sheetOpen}
      onclick={() => (sheetOpen = !sheetOpen)}
    >
      <span class="collapse-title">
        {#if sheetOpen}<ChevronDown size={13} />{:else}<ChevronRight size={13} />{/if}
        <Grid3x3 size={12} />
        <span>Glyph Sheet Batch Slicer</span>
      </span>
      <span class="collapse-hint num">{cols}×{rows} · {chars.length} chars</span>
    </button>

    {#if sheetOpen}
      <div class="sheet-body">
        <label class="num-field">
          <span>Cols</span>
          <input type="number" min="1" max="32" bind:value={cols} />
        </label>
        <label class="num-field">
          <span>Rows</span>
          <input type="number" min="1" max="32" bind:value={rows} />
        </label>
        <label class="chars-field">
          <span>Chars</span>
          <input type="text" bind:value={chars} spellcheck="false" placeholder="ABCDEFGHIJKLMNOPQRSTUVWXYZ" />
        </label>
        <button
          type="button"
          class="btn-inline accent"
          disabled={busy || !imageBytes?.length || !chars.length}
          onclick={handleTraceSheet}
        >
          <Grid3x3 size={12} />Trace Sheet Into Project
        </button>
      </div>
    {/if}
  </div>

  <!-- Skeleton / Stroke Expansion Bar -->
  <div class="expansion-bar">
    <div class="exp-group">
      <div class="exp-head">
        <span class="exp-title"><PenTool size={12} />Outline Stroke</span>
        <label class="toggle-chip compact" class:on={roundCaps}>
          <input type="checkbox" bind:checked={roundCaps} />
          <span>Round Caps</span>
        </label>
        <button
          type="button"
          class="btn-inline"
          disabled={busy}
          onclick={handleOutlineStroke}
        >
          Expand Stroke
        </button>
      </div>
      <label class="slider-row">
        <span class="s-lbl">Width</span>
        <input type="range" min="6" max="120" step="1" bind:value={strokeWidth} />
        <span class="s-val num">{strokeWidth}</span>
      </label>
    </div>

    <div class="exp-divider"></div>

    <div class="exp-group exp-nib">
      <div class="exp-head">
        <span class="exp-title"><Feather size={12} />Calligraphic Nib</span>
        <button
          type="button"
          class="btn-inline accent"
          disabled={busy}
          onclick={handleCalligraphy}
        >
          Sweep Nib
        </button>
      </div>
      <div class="nib-sliders">
        <label class="slider-row">
          <span class="s-lbl">Size</span>
          <input type="range" min="8" max="120" step="1" bind:value={nibSize} />
          <span class="s-val num">{nibSize}</span>
        </label>
        <label class="slider-row">
          <span class="s-lbl">Angle</span>
          <input type="range" min="-90" max="90" step="1" bind:value={nibAngle} />
          <span class="s-val num">{nibAngle}°</span>
        </label>
        <label class="slider-row">
          <span class="s-lbl">Roundness</span>
          <input type="range" min="0.15" max="1.0" step="0.05" bind:value={nibRoundness} />
          <span class="s-val num">{nibRoundness.toFixed(2)}</span>
        </label>
      </div>
    </div>
  </div>
</div>

<style>
  .trace-drawer {
    display: flex;
    flex-direction: column;
    gap: 10px;
    padding: 10px 12px;
    border-radius: 10px;
    background: var(--win);
    border: 1px solid var(--line2);
  }

  .drawer-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }
  .drawer-title {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    color: var(--accent-2);
  }
  .mini {
    width: 24px;
    height: 24px;
    border: 1px solid var(--line);
    border-radius: 6px;
    background: var(--field);
    color: var(--ink2);
    display: grid;
    place-items: center;
  }
  .mini:hover:not(:disabled) {
    color: var(--ink);
    border-color: var(--line2);
  }
  .mini:disabled {
    opacity: 0.45;
    cursor: default;
  }

  .trace-grid {
    display: grid;
    grid-template-columns: 210px minmax(0, 1fr);
    gap: 10px;
    align-items: stretch;
  }
  @media (max-width: 780px) {
    .trace-grid {
      grid-template-columns: 1fr;
    }
  }

  .drop-col {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .sr-input {
    position: absolute;
    width: 1px;
    height: 1px;
    opacity: 0;
    pointer-events: none;
  }
  .dropzone {
    flex: 1;
    min-height: 92px;
    padding: 10px;
    border: 1.5px dashed var(--line2);
    border-radius: 8px;
    background: var(--field);
    color: var(--ink2);
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 4px;
    text-align: center;
    cursor: pointer;
    transition: border-color 0.14s, background-color 0.14s, color 0.14s;
  }
  .dropzone:hover,
  .dropzone.drag-over {
    border-color: var(--accent);
    background: var(--accent-soft);
    color: var(--ink);
  }
  .drop-main {
    font: 600 11px var(--sans);
  }
  .drop-sub {
    font: 500 10px var(--mono);
    color: var(--ink3);
  }

  .preview-card {
    flex: 1;
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 8px;
    border-radius: 8px;
    border: 1px solid var(--line2);
    background: var(--field);
    transition: border-color 0.14s;
  }
  .preview-card.drag-over {
    border-color: var(--accent);
    background: var(--accent-soft);
  }
  .thumb {
    width: 58px;
    height: 58px;
    flex: none;
    object-fit: contain;
    border-radius: 6px;
    border: 1px solid var(--line);
    background: repeating-conic-gradient(var(--chip) 0% 25%, transparent 0% 50%) 50% / 10px 10px;
  }
  .file-meta {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .file-name {
    font: 600 11px var(--sans);
    color: var(--ink);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .file-size {
    font: 500 10px var(--mono);
    color: var(--ink3);
  }
  .file-actions {
    display: flex;
    align-items: center;
    gap: 4px;
    margin-top: 2px;
  }
  .file-err {
    font: 500 10.5px var(--sans);
    color: var(--danger);
  }

  .opts-col {
    display: flex;
    flex-direction: column;
    justify-content: space-between;
    gap: 8px;
    padding: 8px 10px;
    border-radius: 8px;
    background: var(--side);
    border: 1px solid var(--line);
  }
  .mode-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    flex-wrap: wrap;
  }
  .opt-lbl {
    font: 600 11px var(--sans);
    color: var(--ink2);
  }
  .mode-switch {
    display: inline-flex;
    padding: 2px;
    border-radius: 8px;
    background: var(--field);
    border: 1px solid var(--line2);
    gap: 2px;
  }
  .mode-btn {
    height: 24px;
    padding: 0 9px;
    border: 0;
    border-radius: 6px;
    background: transparent;
    color: var(--ink2);
    font: 600 11px var(--sans);
    display: inline-flex;
    align-items: center;
    gap: 5px;
    transition: all 0.14s;
  }
  .mode-btn:hover {
    color: var(--ink);
  }
  .mode-btn.active {
    background: var(--accent);
    color: #fff;
  }

  .slider-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(175px, 1fr));
    gap: 6px 14px;
  }
  .slider-row {
    display: grid;
    grid-template-columns: 64px minmax(0, 1fr) 36px;
    align-items: center;
    gap: 7px;
  }
  .s-lbl {
    font-size: 11px;
    color: var(--ink2);
  }
  .s-val {
    font: 500 11px var(--mono);
    color: var(--ink3);
    text-align: right;
  }
  .slider-row input[type="range"] {
    -webkit-appearance: none;
    appearance: none;
    height: 3px;
    border-radius: 3px;
    background: var(--line2);
    outline: none;
    width: 100%;
  }
  .slider-row input[type="range"]::-webkit-slider-thumb {
    -webkit-appearance: none;
    width: 11px;
    height: 11px;
    border-radius: 50%;
    background: var(--accent);
    cursor: pointer;
  }

  .checks-action-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    flex-wrap: wrap;
  }
  .check-group {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
  }
  .toggle-chip {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    height: 24px;
    padding: 0 9px;
    border-radius: 7px;
    border: 1px solid var(--line);
    background: var(--field);
    color: var(--ink2);
    font: 600 11px var(--sans);
    cursor: pointer;
  }
  .toggle-chip input {
    accent-color: var(--accent);
    margin: 0;
  }
  .toggle-chip.on {
    border-color: var(--accent);
    background: var(--accent-soft);
    color: var(--ink);
  }

  .btn-inline {
    height: 24px;
    padding: 0 9px;
    border: 1px solid var(--line2);
    border-radius: 7px;
    background: var(--field);
    color: var(--ink2);
    font: 600 11px var(--sans);
    display: inline-flex;
    align-items: center;
    gap: 5px;
    white-space: nowrap;
  }
  .btn-inline:hover:not(:disabled) {
    color: var(--ink);
    border-color: var(--accent-2);
  }
  .btn-inline.accent {
    background: var(--accent-soft);
    border-color: var(--accent);
    color: var(--accent);
  }
  .btn-inline.primary-trace:not(:disabled) {
    background: var(--accent);
    border-color: var(--accent);
    color: #fff;
  }
  .btn-inline:disabled {
    opacity: 0.45;
    cursor: default;
  }

  .sub-section {
    border-radius: 8px;
    border: 1px solid var(--line);
    background: var(--side);
    overflow: hidden;
  }
  .collapse-head {
    width: 100%;
    padding: 6px 10px;
    border: 0;
    background: transparent;
    color: var(--ink2);
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    font: 600 11px var(--sans);
  }
  .collapse-head:hover {
    color: var(--ink);
    background: var(--hov);
  }
  .collapse-title {
    display: inline-flex;
    align-items: center;
    gap: 5px;
  }
  .collapse-hint {
    font: 500 10.5px var(--mono);
    color: var(--ink3);
  }
  .sheet-body {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px;
    padding: 8px 10px;
    border-top: 1px solid var(--line);
  }
  .num-field,
  .chars-field {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    height: 24px;
    padding: 0 7px;
    border-radius: 6px;
    background: var(--field);
    border: 1px solid var(--line);
    font: 600 10.5px var(--sans);
    color: var(--ink2);
  }
  .num-field input {
    width: 42px;
    border: 0;
    outline: 0;
    background: transparent;
    color: var(--ink);
    font: 600 11px var(--mono);
    text-align: right;
  }
  .chars-field {
    flex: 1;
    min-width: 160px;
  }
  .chars-field input {
    width: 100%;
    min-width: 0;
    border: 0;
    outline: 0;
    background: transparent;
    color: var(--ink);
    font: 600 11px var(--mono);
  }

  .expansion-bar {
    display: flex;
    flex-wrap: wrap;
    align-items: stretch;
    gap: 10px;
    padding: 8px 10px;
    border-radius: 8px;
    background: var(--side);
    border: 1px solid var(--line);
  }
  .exp-group {
    flex: 1;
    min-width: 210px;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .exp-nib {
    flex: 1.5;
    min-width: 280px;
  }
  .exp-divider {
    width: 1px;
    background: var(--line);
    align-self: stretch;
  }
  @media (max-width: 720px) {
    .exp-divider {
      width: 100%;
      height: 1px;
    }
  }
  .exp-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 6px;
    flex-wrap: wrap;
  }
  .exp-title {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    font: 600 11px var(--sans);
    color: var(--ink);
  }
  .nib-sliders {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(145px, 1fr));
    gap: 6px 12px;
  }
  .svg-ai-panel {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .svg-status-row {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
  }
  .svg-pill {
    font: 600 10.5px var(--sans);
    padding: 2px 8px;
    border-radius: 999px;
    background: var(--field);
    border: 1px solid var(--line);
    color: var(--ink2);
  }
  .svg-pill.ready {
    color: var(--accent-2);
    border-color: var(--accent);
  }
  .svg-pull-hint {
    font-size: 10.5px;
    color: var(--ink2);
  }
  .svg-live-box {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 6px 8px;
    border-radius: 8px;
    background: var(--side);
    border: 1px solid var(--line);
  }
  .svg-live-img {
    width: 64px;
    height: 64px;
    object-fit: contain;
    background: #fff;
    border-radius: 6px;
    border: 1px solid var(--line);
  }
  .svg-live-meta {
    display: flex;
    flex-direction: column;
    gap: 6px;
    font-size: 11px;
    color: var(--ink2);
  }
  .svg-apply-actions {
    display: flex;
    gap: 6px;
    flex-wrap: wrap;
  }
</style>

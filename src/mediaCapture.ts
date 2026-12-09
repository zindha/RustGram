import { t } from './i18n';
export type CaptureKind = 'voice' | 'round';
export interface CaptureResult { blob: Blob; kind: CaptureKind; duration: number }
export interface MediaCaptureSession {
  stream: MediaStream;
  finished: Promise<CaptureResult>;
  stop: () => Promise<CaptureResult>;
  discard: () => void;
}

/** Owns every recording resource. Discard also settles a pending stop. */
export async function startMediaCapture(kind: CaptureKind, signal: AbortSignal, canvas: HTMLCanvasElement | null): Promise<MediaCaptureSession> {
  if (signal.aborted) throw new DOMException(t("Recording cancelled"), 'AbortError');
  if (!navigator.mediaDevices?.getUserMedia || typeof MediaRecorder === 'undefined') {
    throw new Error(t("Recording is unavailable. Use the desktop app with microphone/camera access, or attach a file."));
  }
  const stream = await navigator.mediaDevices.getUserMedia({
    audio: { echoCancellation: true, noiseSuppression: true },
    video: kind === 'round' ? { facingMode: 'user', width: { ideal: 480 }, height: { ideal: 480 }, frameRate: { ideal: 30 } } : false,
  });
  if (signal.aborted) { stream.getTracks().forEach((track) => track.stop()); throw new DOMException(t("Recording cancelled"), 'AbortError'); }
  let context: AudioContext | undefined;
  let frame = 0;
  let disposed = false;
  let discarded = false;
  let recorder: MediaRecorder;
  const chunks: Blob[] = [];
  let bytes = 0;
  const started = performance.now();
  // ES2022/WebView baseline does not expose Promise.withResolvers.
  let resolveResult!: (result: CaptureResult) => void;
  let rejectResult!: (cause: unknown) => void;
  const result = new Promise<CaptureResult>((resolve, reject) => { resolveResult = resolve; rejectResult = reject; });
  // An early device error must not become an unhandled rejection before Stop.
  void result.catch(() => undefined);
  function cleanup() {
    if (disposed) return;
    disposed = true;
    cancelAnimationFrame(frame);
    stream.getTracks().forEach((track) => track.stop());
    if (context) void context.close().catch(() => undefined);
    signal.removeEventListener('abort', discard);
  }
  function discard() {
    discarded = true;
    if (recorder && recorder.state !== 'inactive') recorder.stop();
    chunks.length = 0;
    cleanup();
    rejectResult(new DOMException(t("Recording discarded"), 'AbortError'));
  }
  try {
    const choices = kind === 'voice' ? ['audio/webm;codecs=opus', 'audio/ogg;codecs=opus', 'audio/mp4'] : ['video/webm;codecs=vp8,opus', 'video/webm', 'video/mp4'];
    const mimeType = choices.find((mime) => MediaRecorder.isTypeSupported(mime));
    recorder = new MediaRecorder(stream, mimeType ? { mimeType } : undefined);
    recorder.ondataavailable = ({ data }) => {
      if (discarded || !data.size) return;
      bytes += data.size;
      if (bytes > 64 * 1024 * 1024) {
        rejectResult(new Error(t("Recording exceeds 64 MB. Record a shorter clip.")));
        discard();
      } else chunks.push(data);
    };
    recorder.onerror = () => { rejectResult(new Error(t("The recording device failed. Check microphone/camera access and try again."))); discard(); };
    recorder.onstop = () => {
      const duration = (performance.now() - started) / 1000;
      cleanup();
      if (discarded) return;
      const blob = new Blob(chunks, { type: recorder.mimeType });
      chunks.length = 0;
      if (!blob.size) rejectResult(new Error(t("No recording was captured. Check the microphone/camera and try again.")));
      else resolveResult({ blob, kind, duration });
    };
    if (canvas) {
      context = new AudioContext();
      const source = context.createMediaStreamSource(stream);
      const analyser = context.createAnalyser();
      analyser.fftSize = 256;
      source.connect(analyser);
      const samples = new Uint8Array(analyser.fftSize);
      const drawing = canvas.getContext('2d');
      const draw = () => {
        if (disposed || !drawing) return;
        analyser.getByteTimeDomainData(samples);
        drawing.clearRect(0, 0, canvas.width, canvas.height);
        drawing.strokeStyle = '#235fa4';
        drawing.lineWidth = 2;
        drawing.beginPath();
        for (let i = 0; i < samples.length; i++) {
          const x = i * canvas.width / (samples.length - 1);
          const y = samples[i] / 255 * canvas.height;
          if (i === 0) drawing.moveTo(x, y); else drawing.lineTo(x, y);
        }
        drawing.stroke();
        frame = requestAnimationFrame(draw);
      };
      draw();
    }
    signal.addEventListener('abort', discard, { once: true });
    recorder.start(250);
    return {
      stream,
      finished: result,
      stop: () => { if (recorder.state !== 'inactive') recorder.stop(); return result; },
      discard,
    };
  } catch (cause) { cleanup(); throw cause; }
}

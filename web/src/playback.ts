import { contentType } from './player';

/** Listed bounds in Unix seconds, rounded outwards by the recorder. */
export type Span = [start: number, end: number];

export interface Events {
  time: (seconds: number) => void;
  skipped: (from: number, to: number) => void;
  ended: () => void;
  failed: (message: string) => void;
  expired: () => void;
}

const AHEAD = 30;
const BEHIND = 30;
// Media time zero lies before any segment that overlaps the selected hour.
const LEAD = 300;

/** Start of the local clock hour, including zones with half-hour offsets. */
export function hourOf(time: number, offsetMinutes = new Date(time * 1000).getTimezoneOffset()) {
  const local = time - offsetMinutes * 60;
  return time - (((local % 3600) + 3600) % 3600);
}

/** The segment holding this time, otherwise the first one after it. */
export function locate(spans: Span[], time: number) {
  const after = spans.findIndex(span => span[0] > time);
  const last = (after < 0 ? spans.length : after) - 1;
  if (last >= 0 && spans[last][1] > time) return last;
  return after < 0 ? undefined : after;
}

function child(data: DataView, path: string[], from = 0, to = data.byteLength): number {
  for (let at = from; at + 8 <= to;) {
    const size = data.getUint32(at);
    const kind = String.fromCharCode(...[4, 5, 6, 7].map(i => data.getUint8(at + i)));
    if (size < 8 || at + size > to) break;
    if (kind === path[0]) return path.length === 1 ? at + 8 : child(data, path.slice(1), at + 8, at + size);
    at += size;
  }
  throw Error('Invalid recording');
}

/** First sample on the camera's own stream clock, in seconds. */
export function streamTime(clip: ArrayBuffer) {
  const data = new DataView(clip);
  const scale = data.getUint32(child(data, ['moov', 'trak', 'mdia', 'mdhd']) + 12);
  return Number(data.getBigUint64(child(data, ['moof', 'traf', 'tfdt']) + 4)) / scale;
}

/**
 * Shift from the stream clock to media time. Keep the previous shift while it
 * agrees with the listed second, so consecutive segments join without a seam.
 * A reconnected camera restarts its clock and needs a new shift.
 */
export function shift(previous: number | undefined, stream: number, listed: number) {
  if (previous !== undefined && Math.abs(stream + previous - listed) < 1.05) return previous;
  return listed - stream;
}

const pause = (ms: number) => new Promise<void>(resolve => setTimeout(resolve, ms));

/** null: retention removed the footage. Transient failures are retried. */
async function download(url: string, signal: AbortSignal): Promise<ArrayBuffer | null | 'expired'> {
  for (let attempt = 1; ; attempt++) {
    try {
      const reply = await fetch(url, { cache: 'no-store', signal });
      if (reply.status === 404) return null;
      if (reply.status === 401 || reply.status === 403) return 'expired';
      if (reply.ok) return await reply.arrayBuffer();
    } catch (error) { if (signal.aborted) throw error; }
    if (attempt === 3) throw Error('The recorder did not send this footage.');
    await pause(1000);
  }
}

function mediaSource(video: HTMLVideoElement): MediaSource | undefined {
  if (window.MediaSource) return new MediaSource();
  // iPhone offers only the managed variant, and only without remote playback.
  const managed = (window as { ManagedMediaSource?: typeof MediaSource }).ManagedMediaSource;
  if (!managed) return undefined;
  video.disableRemotePlayback = true;
  return new managed();
}

/** Plays one hour of listed segments. Holds about a minute of video at a time. */
export function play(video: HTMLVideoElement, camera: string, spans: Span[], start: number, events: Events) {
  const source = mediaSource(video);
  if (!source) {
    events.failed('This browser cannot play recordings.');
    return { seek: () => {}, stop: () => {} };
  }
  const base = spans[0][0] - LEAD;
  const url = URL.createObjectURL(source);
  let buffer: SourceBuffer | undefined;
  let request = new AbortController();
  let closed = false;
  let delay: number | undefined;
  let next = 0;
  let loadedTo = 0;
  let last = -1;

  // Every buffer operation runs on this chain, one at a time.
  const opened = new Promise<void>(resolve => { source.onsourceopen = () => resolve(); });
  let work: Promise<void> = opened;

  function fail(error: unknown) {
    if (closed) return;
    stop();
    events.failed(error instanceof Error && !(error instanceof DOMException)
      ? error.message : 'This browser cannot play this footage.');
  }
  function apply(change: (target: SourceBuffer) => void) {
    return new Promise<void>((resolve, reject) => {
      const target = buffer!;
      target.onupdateend = () => resolve();
      target.onerror = () => reject(Error('This footage is damaged or uses an unsupported format.'));
      change(target);
      if (!target.updating) resolve();
    });
  }
  async function append(clip: ArrayBuffer, listed: number, previous?: number) {
    const type = contentType(clip);
    if (buffer) buffer.changeType(type);
    else buffer = source!.addSourceBuffer(type);
    const offset = shift(previous, streamTime(clip), listed);
    buffer.timestampOffset = offset;
    if (video.currentTime - BEHIND * 2 > 0 && buffer.buffered.length &&
        video.currentTime - buffer.buffered.start(0) > BEHIND * 2)
      await apply(target => target.remove(0, video.currentTime - BEHIND));
    await apply(target => target.appendBuffer(clip));
    return offset;
  }
  async function fill(time: number, signal: AbortSignal) {
    if (signal.aborted) return;
    source!.duration = LEAD * 2 + 3600 + spans[0][1] - spans[0][0];
    if (buffer?.buffered.length) await apply(target => target.remove(0, Infinity));
    const position = Math.max(time, spans[next][0]);
    video.currentTime = position - base;
    loadedTo = position;
    let offset: number | undefined;
    void video.play().catch(() => {});
    while (!signal.aborted) {
      if (next >= spans.length || loadedTo - (video.currentTime + base) > AHEAD) {
        await pause(250);
        continue;
      }
      const [from, to] = spans[next];
      const clip = await download(`/api/${encodeURIComponent(camera)}/recordings/${from}-${to}.mp4`, signal);
      if (signal.aborted) return;
      if (clip === 'expired') { stop(); return events.expired(); }
      if (clip) offset = await append(clip, from - base, offset);
      loadedTo = to;
      next++;
    }
  }
  function seek(time: number) {
    if (closed) return;
    request.abort();
    clearTimeout(delay);
    const index = locate(spans, time);
    if (index === undefined) { video.pause(); return events.ended(); }
    if (spans[index][0] > time) events.skipped(time, spans[index][0]);
    // Dragging the slider must not request a clip for every step.
    delay = window.setTimeout(() => {
      const { signal } = request = new AbortController();
      work = work.then(() => {
        next = index;
        return fill(time, signal);
      }).catch(error => { if (!signal.aborted) fail(error); });
    }, 150);
  }

  // Move over missing footage once playback has used up everything before it.
  function watchGaps() {
    const now = video.currentTime;
    const stuck = now === last && !video.paused && !video.seeking;
    last = now;
    const ranges = buffer?.buffered;
    if (!ranges?.length || request.signal.aborted) return;
    let edge = now;
    for (let i = 0; i < ranges.length; i++) {
      if (ranges.start(i) <= now + 0.05 && now < ranges.end(i)) edge = ranges.end(i);
      if (ranges.start(i) > now + 0.05 && edge - now <= (stuck ? 2 : 0.05)) {
        const to = ranges.start(i);
        if (to - edge > 2) events.skipped(edge + base, to + base);
        video.currentTime = to;
        return;
      }
    }
    if (next >= spans.length && edge - now <= (stuck ? 2 : 0.05) && !video.paused) {
      video.pause();
      events.ended();
    }
  }
  const timer = window.setInterval(watchGaps, 400);
  video.ontimeupdate = () => { if (buffer) events.time(video.currentTime + base); };
  video.onerror = () => fail(Error('This browser cannot play this footage.'));
  function stop() {
    closed = true;
    clearInterval(timer);
    clearTimeout(delay);
    request.abort();
    video.ontimeupdate = video.onerror = null;
    video.removeAttribute('src');
    video.load();
    URL.revokeObjectURL(url);
  }
  video.src = url;
  seek(start);
  return { seek, stop };
}

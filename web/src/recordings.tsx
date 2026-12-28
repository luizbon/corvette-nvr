import { useEffect, useRef, useState } from 'react';
import { Icon } from './icons';
import { hourOf, play, type Span } from './playback';

type Row = { start_time: number; end_time: number; continues?: boolean };
class Expired extends Error {}

async function read<T>(path: string, signal: AbortSignal): Promise<T> {
  const reply = await fetch(path, { cache: 'no-store', signal });
  if (reply.status === 401) throw new Expired();
  if (!reply.ok) throw Error();
  return reply.json();
}

const clock = (seconds: number, options: Intl.DateTimeFormatOptions = { second: '2-digit' }) =>
  new Date(seconds * 1000).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', ...options });
const day = (seconds: number) => new Date(seconds * 1000)
  .toLocaleDateString([], { weekday: 'short', day: 'numeric', month: 'short', year: 'numeric' });
function fieldValue(seconds: number) {
  const date = new Date(seconds * 1000);
  return new Date(date.getTime() - date.getTimezoneOffset() * 60000).toISOString().slice(0, 19);
}
function length(seconds: number) {
  return seconds < 90 ? `${Math.round(seconds)} s` : `${Math.round(seconds / 60)} min`;
}

interface PlayerProps {
  camera: string; hour: number; spans: Span[]; start: number;
  moved: (seconds: number) => void; retry: () => void; expired: () => void;
}
function Player({ camera, hour, spans, start, moved, retry, expired }: PlayerProps) {
  const element = useRef<HTMLVideoElement>(null);
  const control = useRef<ReturnType<typeof play>>(undefined);
  const [time, setTime] = useState(start);
  const [paused, setPaused] = useState(true);
  const [notice, setNotice] = useState('');
  const [error, setError] = useState('');
  function show(seconds: number) { setTime(seconds); moved(seconds); }
  useEffect(() => {
    const player = play(element.current!, camera, spans, start, {
      time: show,
      skipped: (from, to) => setNotice(`No footage for ${length(to - from)}. Continued at ${clock(to)}.`),
      ended: () => setNotice('No more footage in this hour.'),
      failed: setError, expired,
    });
    control.current = player;
    return player.stop;
  }, []);
  function seek(seconds: number) {
    setNotice('');
    show(seconds);
    control.current?.seek(seconds);
  }
  function toggle() {
    const video = element.current!;
    if (video.paused) void video.play().catch(() => {});
    else video.pause();
  }
  return <div className="player">
    <video ref={element} muted playsInline onPlay={() => setPaused(false)} onPause={() => setPaused(true)}/>
    {error ? <p role="alert">{error}<button onClick={retry}>Try again</button></p> : <>
      <div className="transport">
        <button aria-label={paused ? 'Play' : 'Pause'} onClick={toggle}><Icon name={paused ? 'play' : 'pause'}/></button>
        <time dateTime={new Date(time * 1000).toISOString()}>{clock(time)}</time>
        <span role="status">{notice}</span>
      </div>
      <div className="strip">
        <svg viewBox="0 0 3600 1" preserveAspectRatio="none" aria-hidden="true">
          {spans.map(([from, to]) => <rect key={`${from}-${to}`} y="0" height="1" x={from - hour} width={to - from}/>)}
        </svg>
        <input type="range" aria-label="Time" aria-valuetext={clock(time)} min={hour} max={hour + 3599} step="1"
          value={Math.min(hour + 3599, Math.max(hour, Math.floor(time)))} onChange={e => seek(Number(e.target.value))}/>
        <div className="scale" aria-hidden="true">{[0, 15, 30, 45, 60].map(minute =>
          <span key={minute}>{clock(hour + minute * 60, {})}</span>)}</div>
      </div>
    </>}
  </div>;
}

type Wanted = { camera: string; time?: number };
type Found = { hour: number; start: number; spans: Span[] };

/** No time means the newest footage. */
async function find({ camera, time }: Wanted, signal: AbortSignal): Promise<Found | null> {
  const path = `/api/${encodeURIComponent(camera)}/recordings`;
  if (time === undefined) {
    const [newest] = await read<Row[]>(path, signal);
    if (!newest) return null;
    time = newest.start_time;
  }
  const hour = hourOf(time);
  const rows = await read<Row[]>(`${path}?start=${hour}&end=${hour + 3600}`, signal);
  return { hour, start: time, spans: rows.map(row => [row.start_time, row.end_time, row.continues]) };
}

export function Recordings({ expired }: { expired: () => void }) {
  const [cameras, setCameras] = useState<string[]>();
  const [wanted, setWanted] = useState<Wanted>();
  const [found, setFound] = useState<Found | null>();
  const [error, setError] = useState('');
  const [attempt, setAttempt] = useState(0);
  const field = useRef<HTMLInputElement>(null);
  const position = useRef<number>(undefined);
  const retry = () => setAttempt(n => n + 1);
  function go(next: Wanted) { setWanted(next); position.current = next.time; }

  useEffect(() => {
    const request = new AbortController();
    async function load() {
      setError('');
      setFound(undefined);
      try {
        if (!wanted) {
          const config = await read<{ cameras: Record<string, unknown> }>('/api/config', request.signal);
          const names = Object.keys(config.cameras).sort();
          setCameras(names);
          if (names.length) setWanted({ camera: names[0] });
          return;
        }
        const result = await find(wanted, request.signal);
        if (request.signal.aborted) return;
        position.current = result?.start;
        setFound(result);
        if (field.current && result) field.current.value = fieldValue(result.start);
      } catch (reason) {
        if (request.signal.aborted) return;
        if (reason instanceof Expired) return expired();
        setError('Could not load recordings.');
      }
    }
    void load();
    return () => request.abort();
  }, [wanted, attempt, expired]);

  const camera = wanted?.camera;
  const move = (hours: number) => camera && found && go({ camera, time: found.hour + hours * 3600 });
  function openField() {
    const time = Date.parse(field.current!.value) / 1000;
    if (camera && time > 0) go({ camera, time: Math.floor(time) });
  }
  return <section className="live recordings">
    <div className="toolbar"><h1>Recordings</h1>
      {camera && <div className="finder">
        <label>Camera<select value={camera} onChange={e => go({ camera: e.target.value, time: position.current && Math.floor(position.current) })}>
          {cameras!.map(id => <option key={id}>{id}</option>)}</select></label>
        <label>Date and time<input ref={field} type="datetime-local" step="1"
          onKeyDown={e => { if (e.key === 'Enter') openField(); }}/></label>
        <button onClick={openField}>Go</button>
        <button onClick={() => go({ camera })}>Latest</button>
      </div>}
    </div>
    {error && <p role="alert">{error}<button onClick={retry}>Try again</button></p>}
    {cameras && !cameras.length && <p className="empty">This account has no cameras.</p>}
    {!error && found === undefined && (!cameras || camera) && <p className="empty" role="status">Loading recordings…</p>}
    {found === null && <p className="empty">Nothing recorded on {camera} yet.</p>}
    {found && <>
      <div className="hours">
        <button aria-label="Previous hour" onClick={() => move(-1)}><Icon name="left"/></button>
        <strong>{day(found.hour)}, {clock(found.hour, {})}–{clock(found.hour + 3600, {})}</strong>
        <button aria-label="Next hour" disabled={(found.hour + 3600) * 1000 > Date.now()} onClick={() => move(1)}><Icon name="arrow"/></button>
      </div>
      {found.spans.length
        ? <Player key={`${camera}:${found.start}:${attempt}`} camera={camera!} {...found} moved={time => { position.current = time; }} retry={() => {
            go({ camera: camera!, time: position.current && Math.floor(position.current) }); retry(); }} expired={expired}/>
        : <p className="empty">No footage of {camera} in this hour.</p>}
    </>}
  </section>;
}

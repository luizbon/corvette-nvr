import { useCallback, useEffect, useRef, useState, type SubmitEvent } from 'react';
import { createRoot } from 'react-dom/client';
import { followAdmissions, type Admissions } from './admissions';
import { Icon } from './icons';
import { watch } from './player';
import { Recordings } from './recordings';

function Brand() {
  return <div className="brand"><img alt="" width="42" height="42" src="/icon-192.png"/>Corvette <span>NVR</span></div>;
}

async function request(path: string, body?: object) {
  return fetch(path, body ? {
    method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body),
  } : {});
}
async function read<T>(path: string): Promise<T> {
  const response = await request(path);
  if (!response.ok) throw Error('Session unavailable');
  return response.json();
}

function Login({ refresh }: { refresh: () => void }) {
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  async function login(event: SubmitEvent<HTMLFormElement>) {
    event.preventDefault();
    const form = event.currentTarget;
    const data = new FormData(form);
    form.reset();
    setBusy(true);
    try {
      const response = await request('/api/login', Object.fromEntries(data));
      if (response.ok) return refresh();
      setError(response.status === 429 ? 'Too many attempts. Wait and try again.' : 'Check your username and password.');
    } catch { setError('Recorder unavailable. Try again.'); }
    finally { setBusy(false); }
  }
  return <section className="login">
    <div className="landscape" aria-hidden="true"><span>01 &nbsp; / &nbsp; LIVE VIEW</span><b>+</b></div>
    <form onSubmit={login}>
      <Brand/>
      <h1>Sign in</h1><p>Access your local camera system.</p>
      <label>Username<input required name="user" autoComplete="username" autoCapitalize="none" spellCheck="false"/></label>
      <label>Password<input required type="password" name="password" autoComplete="current-password"/></label>
      {error && <p role="alert">{error}</p>}
      <button className="primary" disabled={busy}>{busy ? 'Signing in…' : 'Sign in'}<Icon name="arrow"/></button>
      <small><Icon name="lock"/>Secure local connection</small>
    </form>
  </section>;
}

type Account = { username: string; role: string };
type Dashboard = Account & { favorites: string[] };
async function dashboard(): Promise<Dashboard | null> {
  if (!await read<boolean>('/session')) return null;
  const account = await read<Account>('/api/profile');
  const favorites = await read<string[]>('/api/favorites');
  return { ...account, favorites };
}

interface TileProps {
  id: string;
  focused: boolean;
  favorite: boolean;
  busy: boolean;
  focus: () => void;
  toggle: () => void;
}
function Tile({id, focused, favorite, busy, focus, toggle}: TileProps) {
  const element = useRef<HTMLVideoElement>(null);
  const [status, setStatus] = useState('Connecting');
  const [sound, setSound] = useState(false);
  useEffect(() => watch(element.current!, id, setStatus), [id]);
  useEffect(() => { if (!focused) setSound(false); }, [focused]);
  return <article>
    <button className="frame" onClick={focus} aria-label={focused ? 'Exit focus' : `Focus ${id}`}>
      <video ref={element} muted={!focused || !sound} playsInline/>
      <span className="badge" data-live={status === 'Live'}>{status}</span>
      <span className="expand"><Icon name="expand"/></span>
    </button>
    <footer><strong>{id}</strong>
      {focused && <button aria-label="Audio" aria-pressed={sound} onClick={() => setSound(!sound)}><Icon name="audio"/></button>}
      <button aria-label={`Favorite ${id}`} aria-pressed={favorite} disabled={busy} onClick={toggle}><Icon name="star"/></button>
    </footer>
  </article>;
}

function pageSize() {
  const hints = navigator as Navigator & {connection?: {saveData: boolean}};
  if (hints.connection?.saveData || navigator.hardwareConcurrency <= 2) return 1;
  return matchMedia('(max-width: 720px)').matches ? 2 : 4;
}
interface LiveProps { data: Dashboard; saved: (favorites: string[]) => void; expired: () => void }
function Live({ data, saved, expired }: LiveProps) {
  const { favorites } = data;
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');
  const [filtered, setFiltered] = useState(false);
  const [cameras, setCameras] = useState<Admissions>();
  const [selected, setSelected] = useState<{id: string; generation: number}>();
  useEffect(() => followAdmissions(data.username, next => {
    setCameras(next);
    setSelected(old => old && next?.[old.id] === old.generation ? old : undefined);
  }, expired), [data.username, expired]);
  const focus = selected?.id;
  const ids = Object.keys(cameras ?? {}).sort();
  const [offset, setOffset] = useState(0);
  const [size, setSize] = useState(pageSize);
  const group = filtered ? ids.filter(id => favorites.includes(id)) : ids;
  const start = offset < group.length ? offset : 0;
  const visible = focus ? [focus] : group.slice(start, start + size);
  function select(starred: boolean) {
    setSelected(undefined); setFiltered(starred); setOffset(0);
  }
  useEffect(() => {
    const resize = () => { setSize(pageSize()); setOffset(0); };
    const key = (e: KeyboardEvent) => { if (e.key === 'Escape') setSelected(undefined); };
    window.addEventListener('resize', resize);
    window.addEventListener('keydown', key);
    return () => { window.removeEventListener('resize', resize); window.removeEventListener('keydown', key); };
  }, []);
  async function toggle(id: string) {
    const cameras = favorites.includes(id) ? favorites.filter(x => x !== id) : [...favorites, id];
    setSaving(true); setError('');
    try {
      const result = await request('/api/favorites', { username: data.username, cameras });
      if (!result.ok) throw Error();
      saved(cameras);
      if (filtered) setSelected(undefined);
    } catch { setError('Could not save favorites. Try again.'); }
    finally { setSaving(false); }
  }
  return <section className="live">
    <div className="toolbar">
      <h1>Live view</h1>
      {focus ? <button onClick={() => setSelected(undefined)}><Icon name="left"/>Back to grid</button> :
        <nav aria-label="Camera groups">
          <button aria-pressed={!filtered} onClick={() => select(false)}><Icon name="grid"/>All cameras</button>
          <button aria-pressed={filtered} disabled={saving} onClick={() => select(true)}><Icon name="star"/>Favorites</button>
        </nav>}
    </div>
    {error && <p role="alert">{error}</p>}
    {!cameras && <p className="empty" role="status">Checking available cameras…</p>}
    {cameras && !visible.length && <p className="empty">{filtered ? 'No favorites are available right now.' : 'No enabled cameras are available for this account.'}</p>}
    <div className="grid">{cameras && visible.map(id => <Tile key={`${id}:${cameras[id]}`} id={id} focused={!!focus}
      favorite={favorites.includes(id)} busy={saving} toggle={() => toggle(id)} focus={() => setSelected(focus ? undefined : {id, generation: cameras[id]})}/>)}</div>
    {!focus && group.length > size && <div className="pager">
      <button aria-label="Previous cameras" disabled={!start} onClick={() => setOffset(start - size)}><Icon name="left"/></button>
      {start+1}–{start+visible.length} of {group.length}
      <button aria-label="Next cameras" disabled={start+size >= group.length} onClick={() => setOffset(start+size)}><Icon name="arrow"/></button>
    </div>}
  </section>;
}

type View = 'Live' | 'Recordings';
function App() {
  const [view, setView] = useState<View>('Live');
  const [data, setData] = useState<Dashboard | null>();
  const [failure, setFailure] = useState('');
  async function refresh() {
    setFailure('');
    try { setData(await dashboard()); }
    catch { setFailure('Cannot reach the recorder.'); }
  }
  useEffect(() => { void refresh(); }, []);
  const expired = useCallback(() => setData(null), []);
  async function signOut() {
    setData(undefined);
    setView('Live');
    try {
      const response = await request('/api/logout', {});
      if (!response.ok && response.status !== 401) throw Error();
      setData(null);
    } catch { setFailure('Sign out failed. Check your connection and retry.'); }
  }
  if (failure) return <div className="empty" role="alert">{failure}<button onClick={refresh}>Retry</button></div>;
  if (data === undefined) return <div className="empty">Connecting…</div>;
  if (!data) return <Login refresh={refresh}/>;
  return <>
    <header><Brand/>
      <nav aria-label="Views">{(['Live', 'Recordings'] as const).map(name =>
        <button key={name} aria-current={view === name ? 'page' : undefined} onClick={() => setView(name)}>{name}</button>)}</nav>
      <span className="user">{data.username}</span>
      <button aria-label="Sign out" title="Sign out" onClick={signOut}><Icon name="logout"/></button></header>
    {view === 'Live'
      ? <Live key={data.username} data={data} expired={expired} saved={favorites => setData(old => old && {...old, favorites})}/>
      : <Recordings key={data.username} expired={expired}/>}
  </>;
}
if ('serviceWorker' in navigator) void navigator.serviceWorker.register('/sw.js').catch(() => {});
createRoot(document.getElementById('app')!).render(<App/>);

const icons = {
  expand: 'M4 9V4h5m6 0h5v5m0 6v5h-5M9 20H4v-5',
  logout: 'M10 4H4v16h6m-1-8h12m-5-5 5 5-5 5',
  star: 'M12 2.5l3 6.1 6.8 1-4.9 4.8 1.1 6.7-6-3.1-6 3.1 1.1-6.7-4.9-4.8 6.8-1Z',
  grid: 'M3 3h7v7H3ZM14 3h7v7h-7ZM3 14h7v7H3ZM14 14h7v7h-7Z',
  arrow: 'M4 12h16m-7-7 7 7-7 7',
  left: 'M20 12H4m7-7-7 7 7 7',
  lock: 'M5 10h14v11H5zM8 10V7a4 4 0 1 1 8 0v3m-4 5v2',
  play: 'M7 4l13 8-13 8Z',
  pause: 'M8 5v14M16 5v14',
  audio: 'M4 10h4l5-5v14l-5-5H4zm13-2a6 6 0 0 1 0 8',
};
export function Icon({ name }: { name: keyof typeof icons }) {
  return <svg width="20" height="20" viewBox="0 0 24 24" aria-hidden="true" fill="none"
    stroke="currentColor" strokeWidth="1.7" strokeLinejoin="round" strokeLinecap="round"><path d={icons[name]} /></svg>;
}

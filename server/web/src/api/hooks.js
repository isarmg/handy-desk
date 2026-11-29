import { useEffect, useRef, useState } from 'react';
import { ApiError, request } from './request.js';

export function useAction(onExpired) {
  const inFlight = useRef(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState(null);
  async function run(action) {
    if (inFlight.current) return;
    inFlight.current = true;
    setBusy(true);
    setError(null);
    try {
      await action();
    } catch (failure) {
      if (failure instanceof ApiError && failure.status === 401 && onExpired) onExpired();
      else setError(failure);
    } finally {
      inFlight.current = false;
      setBusy(false);
    }
  }
  return { run, busy, error, clearError: () => setError(null) };
}

export function useResource(path, session, valid, revision, onExpired, interval = 0) {
  const [resource, setResource] = useState({ data: null, error: null, loading: true });
  useEffect(() => {
    if (!path) return;
    setResource(previous => ({ ...previous, loading: true }));
    const controller = new AbortController();
    let timer;
    async function load() {
      try {
        const data = await request(path, { session, valid, signal: controller.signal });
        if (!controller.signal.aborted) setResource({ data, error: null, loading: false });
      } catch (error) {
        if (!controller.signal.aborted) {
          if (error.status === 401) onExpired();
          else setResource(previous => ({ ...previous, error, loading: false }));
        }
      } finally {
        if (interval && !controller.signal.aborted) timer = setTimeout(load, interval);
      }
    }
    void load();
    return () => {
      controller.abort();
      clearTimeout(timer);
    };
  }, [path, session, valid, revision, onExpired, interval]);
  return resource;
}

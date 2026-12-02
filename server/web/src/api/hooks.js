import { useEffect, useRef, useState } from 'react';
import { ApiError, request } from './request.js';

export function useAction(onExpired) {
  const active = useRef(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState(null);
  useEffect(() => () => {
    active.current?.abort();
    active.current = null;
  }, []);

  async function run(action, onSuccess) {
    if (active.current) return;
    const controller = new AbortController();
    active.current = controller;
    setBusy(true);
    setError(null);
    try {
      const result = await action(controller.signal);
      if (!controller.signal.aborted) onSuccess(result);
    } catch (failure) {
      if (controller.signal.aborted) return;
      if (failure instanceof ApiError && failure.status === 401 && onExpired) onExpired();
      else setError(failure);
    } finally {
      if (active.current === controller) {
        active.current = null;
        setBusy(false);
      }
    }
  }
  return { run, busy, error };
}

export function useResource(path, session, valid, onExpired) {
  const [resource, setResource] = useState({ data: null, error: null, loading: true });
  const [reload, setReload] = useState(0);
  const activeRead = useRef(null);
  useEffect(() => {
    if (!path) return;
    setResource(previous => ({ ...previous, loading: true }));
    const controller = new AbortController();
    activeRead.current = controller;
    request(path, { session, valid, signal: controller.signal })
      .then(data => {
        if (!controller.signal.aborted) setResource({ data, error: null, loading: false });
      })
      .catch(error => {
        if (controller.signal.aborted) return;
        if (error.status === 401) onExpired();
        else setResource(previous => ({ ...previous, error, loading: false }));
      });
    return () => controller.abort();
  }, [path, session, valid, onExpired, reload]);
  function refresh(update) {
    activeRead.current?.abort();
    setResource(previous => ({ ...previous, data: update ? update(previous.data) : previous.data, loading: true }));
    setReload(value => value + 1);
  }
  return { ...resource, refresh };
}

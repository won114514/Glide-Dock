export interface SmoothProgressState {
  displayed: number;
  reported: number;
  completing: boolean;
}

export interface SmoothStepOptions {
  hasToken: boolean;
  reducedMotion: boolean;
}

const TAU_FINISH = 0.14;
const TAU_CATCHUP = 0.22;
const TAU_CREEP = 3.2;

export function createSmoothProgress(initial = 0): SmoothProgressState {
  const clamped = Math.max(0, Math.min(100, initial));
  return {
    displayed: clamped,
    reported: clamped,
    completing: false,
  };
}

export function stepSmoothProgress(
  state: SmoothProgressState,
  dtSeconds: number,
  options: SmoothStepOptions,
): number {
  const dt = Math.max(0, Math.min(dtSeconds, 0.05));

  if (options.reducedMotion) {
    return state.completing ? 100 : Math.min(99, Math.max(state.displayed, state.reported));
  }

  if (state.completing) {
    const gap = Math.max(0, 100 - state.displayed);
    if (gap < 0.35) {
      return 100;
    }
    const rawSpeed = (gap / TAU_FINISH) * 1.1;
    const speed = Math.max(18, Math.min(140, rawSpeed));
    const next = Math.min(100, state.displayed + speed * dt);
    return 100 - next < 0.35 ? 100 : Math.max(state.displayed, next);
  }

  const softCeiling = !options.hasToken
    ? Math.min(6, Math.max(state.reported, 4))
    : Math.min(98, state.reported + Math.min(12, Math.max(0, (98 - state.reported) * 0.22)));

  let next = state.displayed;

  if (state.displayed < state.reported) {
    const gap = state.reported - state.displayed;
    const rawSpeed = gap / TAU_CATCHUP;
    const speed = Math.max(6, Math.min(68, rawSpeed));
    next = Math.min(state.reported, state.displayed + speed * dt);
  } else if (state.displayed < softCeiling) {
    const gap = softCeiling - state.displayed;
    const speed = Math.min(4.5, gap / TAU_CREEP);
    next = Math.min(softCeiling, state.displayed + speed * dt);
  }

  return Math.max(state.displayed, Math.min(98, next));
}

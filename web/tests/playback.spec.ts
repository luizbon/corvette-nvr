import { expect, test } from '@playwright/test';
import { hourOf, locate, shift, type Span } from '../src/playback';

// @REQ-REC-008
test('playback finds footage by time and keeps each camera clock aligned', () => {
  const spans: Span[] = [[100, 111], [110, 121], [180, 190]];
  expect(locate(spans, 50)).toBe(0);
  expect(locate(spans, 105)).toBe(0);
  expect(locate(spans, 110)).toBe(1);
  expect(locate(spans, 121)).toBe(2);
  expect(locate(spans, 189)).toBe(2);
  expect(locate(spans, 190)).toBeUndefined();
  expect(locate([], 1)).toBeUndefined();

  expect(shift(undefined, 7.3, 300)).toBeCloseTo(292.7);
  // Rounding differs by less than a second: no seam.
  expect(shift(292.7, 17.3, 309.05)).toBe(292.7);
  expect(shift(292.7, 17.3, 310.9)).toBe(292.7);
  // A restarted clock needs a new shift.
  expect(shift(292.7, 0, 380)).toBe(380);

  expect(hourOf(7384, 0)).toBe(7200);
  expect(hourOf(7200, 0)).toBe(7200);
  expect(hourOf(7384, -330)).toBe(5400);
  expect(hourOf(9100, 210)).toBe(9000);
});

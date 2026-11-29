import { compareIds, type GraphInput } from './types';

const DIMENSIONS = 384;

function decodeVector(encoded: string): number[] | undefined {
  let binary: string;
  try {
    binary = atob(encoded);
  } catch {
    return undefined;
  }
  if (binary.length !== DIMENSIONS * Float32Array.BYTES_PER_ELEMENT) {
    return undefined;
  }

  const bytes = Uint8Array.from(binary, (character) => character.charCodeAt(0));
  const view = new DataView(bytes.buffer);
  const vector = Array.from({ length: DIMENSIONS }, (_, index) =>
    view.getFloat32(index * Float32Array.BYTES_PER_ELEMENT, true)
  );
  const norm = Math.sqrt(vector.reduce((sum, value) => sum + value ** 2, 0));
  if (!Number.isFinite(norm) || norm === 0) {
    return undefined;
  }
  // The representative is stored as float32, which can round its norm.
  return vector.map((value) => value / norm);
}

export function decodeGraphVectors({ issues, vectors }: GraphInput) {
  const decoded = new Map<string, number[]>();
  for (const id of issues.map((issue) => issue.id).sort(compareIds)) {
    const encoded = vectors[id];
    const vector = typeof encoded === 'string' && decodeVector(encoded);
    if (vector) {
      decoded.set(id, vector);
    }
  }
  return decoded;
}

export function cosineDistance(left: number[], right: number[]) {
  let dot = 0;
  for (let index = 0; index < left.length; index++) {
    dot += left[index] * right[index];
  }
  if (Math.abs(1 - Math.abs(dot)) <= Number.EPSILON * left.length) {
    return dot > 0 ? 0 : 2;
  }
  return Math.max(0, Math.min(2, 1 - dot));
}

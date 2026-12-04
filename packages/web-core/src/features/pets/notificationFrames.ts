import { imageType, PET_STATES, type PetState } from './format';
import { DEFAULT_PET, restorePreferences } from './library';
import { petImagesApi } from '@/shared/lib/api';

const frameChoices = {
  'running-right': 2,
  jumping: 2,
  failed: 5,
  waving: 1,
  waiting: 2,
} satisfies Partial<Record<PetState, number>>;

export function notificationPetSource(preferences: unknown, owner: string) {
  const { hidden, selected, pets, notificationOwner } =
    restorePreferences(preferences);
  if (hidden || notificationOwner !== owner) return null;
  const custom = pets.find((pet) => pet.key === selected);
  if (custom) {
    return {
      url: petImagesApi.getImageUrl(custom.attachmentId),
      version: custom.manifest.spriteVersionNumber ?? 1,
    };
  }
  return selected === DEFAULT_PET
    ? { url: '/pets/lvk-rabbit/spritesheet.webp', version: 1 as const }
    : null;
}

export async function notificationPetFrames(
  source: NonNullable<ReturnType<typeof notificationPetSource>>,
  signal: AbortSignal
) {
  const response = await fetch(source.url, {
    credentials: 'same-origin',
    signal,
  });
  if (!response.ok) throw new Error('Pet image unavailable');
  const bytes = await response.arrayBuffer();
  const type = imageType(new Uint8Array(bytes), source.version);
  const image = await createImageBitmap(new Blob([bytes], { type }));
  const canvas = document.createElement('canvas');
  try {
    canvas.width = 96;
    canvas.height = 104;
    const context = canvas.getContext('2d', { willReadFrequently: true });
    if (!context) throw new Error('Pet canvas unavailable');
    const icons: Partial<Record<keyof typeof frameChoices, string>> = {};
    for (const [name, preferred] of Object.entries(frameChoices) as [
      keyof typeof frameChoices,
      number,
    ][]) {
      const row = PET_STATES.findIndex((state) => state.name === name);
      const count = PET_STATES[row].durations.length;
      for (let offset = 0; offset < count; offset += 1) {
        const column = (preferred + offset) % count;
        context.clearRect(0, 0, canvas.width, canvas.height);
        context.drawImage(
          image,
          column * 192,
          row * 208,
          192,
          208,
          0,
          0,
          canvas.width,
          canvas.height
        );
        const rgba = context.getImageData(
          0,
          0,
          canvas.width,
          canvas.height
        ).data;
        if (rgba.some((byte, index) => index % 4 === 3 && byte !== 0)) {
          icons[name] = canvas.toDataURL('image/png');
          break;
        }
      }
    }
    return icons;
  } finally {
    image.close();
    canvas.width = 0;
    canvas.height = 0;
  }
}

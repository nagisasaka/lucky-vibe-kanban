import {
  imageType,
  parseManifest,
  PetError,
  validateAtlas,
  type PetManifest,
} from './format';
import { MAX_ZIP, readPetZip } from './zip';

export type SavedPet = {
  key: string;
  attachmentId: string;
  manifest: PetManifest;
  originalManifest: string;
  licenseText: string;
};
export type PetPreferences = {
  selected: string;
  hidden: boolean;
  pets: SavedPet[];
  // The sidebar preferences are instance-wide. Only the user who chose
  // this specific Pet may reuse that selection for personal Push icons.
  notificationOwner?: string;
};
export const DEFAULT_PET = 'lvk-rabbit';
export const DEFAULT_PREFERENCES: PetPreferences = {
  selected: DEFAULT_PET,
  hidden: false,
  pets: [],
};
const uuid = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
export function restorePreferences(value: unknown): PetPreferences {
  try {
    if (!value || typeof value !== 'object') return DEFAULT_PREFERENCES;
    const p = value as PetPreferences;
    if (!Array.isArray(p.pets) || p.pets.length > 12)
      return DEFAULT_PREFERENCES;
    const pets = p.pets.filter((pet) => {
      try {
        if (
          !uuid.test(pet.key) ||
          !uuid.test(pet.attachmentId) ||
          typeof pet.originalManifest !== 'string' ||
          pet.originalManifest.length > 16384 ||
          typeof pet.licenseText !== 'string' ||
          pet.licenseText.length > 65536
        )
          return false;
        parseManifest(new TextEncoder().encode(JSON.stringify(pet.manifest)));
        return true;
      } catch {
        return false;
      }
    });
    const explicitSelection =
      p.selected === DEFAULT_PET || pets.some((pet) => pet.key === p.selected);
    return {
      selected: explicitSelection ? p.selected : DEFAULT_PET,
      hidden: p.hidden === true,
      pets,
      ...(explicitSelection &&
      typeof p.hidden === 'boolean' &&
      pets.length === p.pets.length &&
      typeof p.notificationOwner === 'string' &&
      uuid.test(p.notificationOwner)
        ? { notificationOwner: p.notificationOwner }
        : {}),
    };
  } catch {
    return DEFAULT_PREFERENCES;
  }
}
export async function importPet(file: File): Promise<{
  manifest: PetManifest;
  originalManifest: string;
  licenseText: string;
  image: File;
}> {
  if (file.size > MAX_ZIP) throw new PetError('zip_size', file.size, MAX_ZIP);
  const entries = await readPetZip(new Uint8Array(await file.arrayBuffer()));
  const manifests = [...entries.keys()].filter(
    (name) => name === 'pet.json' || name.endsWith('/pet.json')
  );
  if (manifests.length !== 1) throw new PetError('invalid');
  const path = manifests[0],
    root = path.slice(0, -8);
  const raw = entries.get(path)!;
  const manifest = parseManifest(raw);
  const image = entries.get(root + manifest.spritesheetPath);
  if (!image) throw new PetError('invalid');
  const version = manifest.spriteVersionNumber ?? 1;
  const mime = imageType(image, version);
  const blob = new Blob([new Uint8Array(image)], { type: mime });
  let bitmap: ImageBitmap;
  try {
    bitmap = await createImageBitmap(blob);
  } catch {
    throw new PetError('invalid');
  }
  try {
    validateAtlas(bitmap, bitmap.width, bitmap.height, version);
  } finally {
    bitmap.close();
  }
  const license = [...entries].find(
    ([name]) =>
      /^(license|licence|copying)(\.txt|\.md)?$/i.test(
        name.slice(root.length)
      ) && name.startsWith(root)
  );
  if (license && license[1].length > 65536)
    throw new PetError('license_size', license[1].length, 65536);
  return {
    manifest,
    originalManifest: new TextDecoder().decode(raw),
    licenseText: license ? new TextDecoder().decode(license[1]) : '',
    image: new File([blob], mime === 'image/png' ? 'pet.png' : 'pet.webp', {
      type: mime,
    }),
  };
}

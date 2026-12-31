export function verifyArtifactCredentials(
  includesCredentials: boolean | null | undefined,
  expected: boolean
): void {
  if (includesCredentials !== expected) {
    throw new Error('The backend could not verify the export mode. Update it and try again.');
  }
}

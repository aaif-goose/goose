/**
 * The file is not a `.docx` this engine can read safely (a damaged zip, an
 * unknown encoding, XML that is not well formed). A refusal of one change is
 * not an error: `proposeDocxChanges` and the review functions return it.
 */
export class DocxFormatError extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'DocxFormatError';
  }
}

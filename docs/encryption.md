# Encrypted documents

Since 0.3.0 kasane-pdf **reads** documents encrypted with the Standard
security handler (ISO 32000-2 §7.6). It does **not write** encrypted
documents. This page is the user guide; the design, the review and the
fuzzing record are in [`plans/encryption.md`](plans/encryption.md).

## What is supported

| | supported |
|---|---|
| security handler | `/Standard` only |
| revisions | 2, 3, 4, 5 (Adobe extension level 3), 6 |
| ciphers | RC4 40–128-bit, AES-128-CBC (`/AESV2`), AES-256-CBC (`/AESV3`) |
| crypt filters | `/CF` with `/StmF`, `/StrF`, `/EFF`; `/Identity`; the `/Crypt` stream filter with `/DecodeParms /Name` |
| also | `/EncryptMetadata false`; unencrypted cross-reference streams and signature `/Contents`; object streams (decrypted once, as a whole); incremental updates |
| passwords | empty, user, owner; Unicode text (SASLprep for R5/R6, PDFDocEncoding for R2–R4); R5/R6 truncated to 127 bytes |

## Opening a document

```rust
use kasane_pdf::{Document, Error, OpenOptions};

# fn main() -> Result<(), Error> {
# let data = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/encrypted/enc_r6_aes256.pdf"))?;
// Without a password: the empty user password is tried, as every
// reader does. Most "protected" files (permissions only) open here.
match Document::from_bytes(&data) {
    Ok(_doc) => {}
    Err(Error::Encrypted) => {
        // A password is needed. It is tried as user, then as owner
        // password, and never appears in errors, warnings or `Debug`.
        let doc = Document::open(&data, &OpenOptions::new().with_password("usr"))?;
        let info = doc.encryption().expect("encrypted");
        println!("R{} opened as {:?}", info.revision, info.authenticated_as);
    }
    Err(e) => return Err(e),
}
# Ok(())
# }
```

`OpenOptions` also carries `with_limits` and `with_recovery`, so
`Document::open` replaces the four `from_bytes*` constructors when a
password is involved. `doc.encryption()` is `None` for an unencrypted
document. The CLI takes `--password-file <path>` (`-` reads standard
input; the first line is the password). There is no `--password`
option: command-line arguments are visible to other local users.

## Errors

| error | meaning | what helps |
|---|---|---|
| `Error::Encrypted` | the password (none: the empty one) opens it neither as user nor as owner | another password |
| `Error::Structure` | the `/Encrypt` dictionary is malformed: a required entry missing, a wrong type, inconsistent values (`/V` vs `/R`, crypt-filter key lengths), an altered `/Perms` | nothing — no password can open it |
| `Error::Unsupported { feature: "encryption", .. }` | a handler, revision or crypt-filter method that is not implemented (public-key, `/CFM /None`, `/V 0`, …); a damaged encrypted file whose cross-reference table would have to be rebuilt; a revision-4 short key that only Acrobat's undocumented reading decrypts (strict mode) | recovery mode for the last case; nothing for the others |
| `Error::Unsupported { feature: "writing an encrypted document", .. }` | `redact`, or a rewrite that removes usage rights, on an encrypted document; a writer on a document whose R4 key was zero-padded in recovery mode | — |
| `Error::Parse` | ciphertext that cannot be decrypted (AES data not a whole number of blocks, invalid padding) | — |

On any error no document is returned: there is no partially opened
state, and recovery mode authenticates exactly like strict mode.

## What encryption does and does not mean

- **Permissions are not access control.** `/P` lists what the author
  asks a conforming reader to allow (print, copy, modify, …).
  `EncryptionInfo::permission(bit)` reports the bits; kasane-pdf does
  not enforce them, and anyone who can open a document can read all of
  it.
- **An empty user password gives no confidentiality.**
  `EncryptionInfo::empty_user_password` tells you so: the file opens
  for everyone, whatever the cipher.
- **Opening a file says nothing about how well it was protected.**
  Revisions 2–4 use RC4 and MD5, which are broken; R5's key check is a
  single SHA-256. Only R6 with a strong password is meaningful
  protection, and only as strong as that password. Rust's memory safety
  does not change the strength of the algorithms.
- Decrypted content is plaintext in memory for as long as the
  `Document` lives (as for any reader). Passwords and keys are held in
  buffers that are zeroed when dropped; this is best effort (copies made
  by the optimiser or by dependencies are not covered).

## Writing

`rewrite`, `rewrite_with`, `Edit::rewrite` (and what writes through
it), `Edit::save_incremental` and `Edit::save_incremental_checked`
write an encrypted document encrypted as it is: the same `/Encrypt`
dictionary (written directly in the trailer by a full rewrite, repeated
by an incremental one) and the same `/ID` (a full rewrite of an R5/R6
document without a direct `/ID` pair writes a new one; its key does not
depend on it), so the output opens with the same passwords and reports
the same `EncryptionInfo`. Every string and
stream written is encrypted with the document's key and methods under
the number it is written as (Algorithm 1), with the exceptions of
reading: cross-reference streams, signature `/Contents`, the metadata
stream under `/EncryptMetadata false`; a stream read through a
`/Crypt` filter naming `/Identity` or its type's default method is
written with that default; one naming another method (a stronger one,
or any under `/EFF /Identity` or `/EncryptMetadata false`, which would
leave it in the clear) refuses the write — every write of the document
once such a stream has been read, even an incremental save that would
leave it in the input's bytes. AES initialisation vectors
are derived (SHA-256 of the key, the object number and generation,
whether a string or a stream, and the plaintext), not random: the same
input and edits give the same bytes. Equal ciphertexts reveal equal
plaintexts: two equal strings in one object, or an object an
incremental save writes again unchanged. `/P` is kept and not
enforced: anyone who can open the document can write it (permissions
are advisory, above).

**RC4.** RC4 (R2, R3, and R4 with `/V2`) encrypts every string of an
object with the same keystream, as the format specifies. The writers
keep the document's key, so an object an incremental save writes again
under its number, or a full rewrite writes under a number an input
object had, is encrypted with that number's keystream too: whoever has
both the earlier file and the written one can combine the two
ciphertexts and learn the two plaintexts XORed. Incremental writers in
general do the same. Do not rely on RC4 output when an earlier version
of the document circulates; AES is not affected.

`tests/encrypted_write.rs` writes every fixture revision with both
writers and checks the output reopened with the same password and,
where qpdf is installed, decrypted by qpdf; Poppler and MuPDF were
checked by hand on the same outputs.

Refused (`Error::Unsupported { feature: "writing an encrypted document" }`,
`refusal_reason()` = `Encrypted`): `redact` (it verifies its output by
reading it again, without a password), usage-rights removal, and any
write of a document whose revision-4 key was zero-padded in recovery
mode (the output would not decrypt as its `/Encrypt` dictionary
specifies).

## Not supported

- **Changing** the encryption: writing a document with another
  password, method or permissions, encrypting an unencrypted one, or
  removing the encryption.
- Public-key (`/Adobe.PubSec`) and third-party security handlers.
- Rebuilding the cross-reference table of a damaged encrypted file
  (the scan would read ciphertext before a key exists).
- Strings of a *direct* `/Info` dictionary in the trailer (ISO 32000
  requires an indirect one; a direct one has no object number to derive
  its key from) are returned as stored.

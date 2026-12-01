use crate::tpk::{
    read_envelope, transport,
    verify::{copy_member, Certificates, Operational, PackageSignature},
    Manifest, Member, Package,
};
use anyhow::{ensure, Context, Result};
use std::io::{self, Read, Write};

/// Authenticates a sequential package and emits a selected logical range.
/// Output can precede an error in a later Bao group or transport trailer.
pub fn stream<R: Read>(
    mut reader: R,
    certificates: &Certificates,
    member: &str,
    offset: u64,
    size: Option<u64>,
    output: &mut impl Write,
) -> Result<()> {
    let (package, _) = read_envelope(&mut reader, Some(certificates))?;
    let selected = package
        .members
        .iter()
        .position(|item| item.path == member)
        .context("missing member")?;
    let mut archive =
        transport::StreamReader::new(reader, package.root()?, package.archive_size())?;
    for (index, member) in package.members.iter().enumerate() {
        if index == selected {
            member
                .decode(&mut archive)?
                .copy_range(offset, size, output)?;
        } else {
            ensure!(
                io::copy(&mut (&mut archive).take(member.size), &mut io::sink())? == member.size,
                "truncated stored payload"
            );
        }
    }
    let mut extra = [0];
    ensure!(archive.read(&mut extra)? == 0, "unexpected archive bytes");
    Ok(())
}

/// Authenticates the manifest, then decodes every member of a sequential package.
/// `prepare` runs before any payload is read. Its writer factory receives each
/// authenticated decoded size. Output can precede a later transport error.
pub fn unpack<R: Read, W: Write, F: FnMut(&Member, u64) -> Result<W>>(
    mut reader: R,
    certificates: &Certificates,
    prepare: impl FnOnce(&Manifest) -> Result<F>,
) -> Result<(Package, PackageSignature)> {
    let (package, signer) = read_envelope(&mut reader, Some(certificates))?;
    let mut open_member = prepare(&package.manifest)?;
    let mut archive =
        transport::StreamReader::new(reader, package.root()?, package.archive_size())?;
    for member in &package.members {
        let mut input = member.decode(&mut archive)?;
        let mut output = open_member(member, input.size())?;
        copy_member(&mut input, &mut output)
            .with_context(|| format!("decode member {}", member.path))?;
        output.flush().context(Operational)?;
    }
    archive.finish()?;
    let signature = PackageSignature {
        valid: true,
        certificate_fingerprint: signer,
        role: package.manifest.signing_role(),
    };
    Ok((package, signature))
}

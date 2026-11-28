// ------------ PE Reader ------------
// Just enough of the PE format to list the DLLs an exe imports and the names a DLL exports.

struct Section {
    va: u32,
    size: u32,
    raw: u32,
}

struct Pe<'a> {
    b: &'a [u8],
    directories: usize,
    sections: Vec<Section>,
}

// Reads a little-endian 16-bit number at an offset, failing past the end.
fn u16_at(b: &[u8], at: usize) -> Result<u16, String> {
    b.get(at..at + 2).map(|s| u16::from_le_bytes([s[0], s[1]])).ok_or_else(|| format!("read past the end at {at:#x}"))
}

// Reads a little-endian 32-bit number at an offset, failing past the end.
fn u32_at(b: &[u8], at: usize) -> Result<u32, String> {
    b.get(at..at + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
        .ok_or_else(|| format!("read past the end at {at:#x}"))
}

impl<'a> Pe<'a> {
    // Reads the PE headers and section table, failing on anything that is not a PE image.
    fn open(b: &'a [u8]) -> Result<Self, String> {
        let pe = u32_at(b, 0x3c)? as usize;
        if u32_at(b, pe)? != 0x0000_4550 {
            return Err("not a PE image".into());
        }
        let coff = pe + 4;
        let count = u16_at(b, coff + 2)? as usize;
        let opt_size = u16_at(b, coff + 16)? as usize;
        let opt = coff + 20;
        let pe32plus = u16_at(b, opt)? == 0x20b;
        let directories = if pe32plus { opt + 112 } else { opt + 96 };
        let mut sections = Vec::with_capacity(count);
        for i in 0..count {
            let s = opt + opt_size + i * 40;
            sections.push(Section {
                va: u32_at(b, s + 12)?,
                size: u32_at(b, s + 8)?.max(u32_at(b, s + 16)?),
                raw: u32_at(b, s + 20)?,
            });
        }
        Ok(Pe { b, directories, sections })
    }

    // Returns the address of one data directory, such as the import or export table.
    fn directory(&self, index: usize) -> Result<u32, String> {
        u32_at(self.b, self.directories + index * 8)
    }

    // Turns a loaded address into a file offset, or nothing when no section holds it.
    fn offset(&self, rva: u32) -> Option<usize> {
        let s = self.sections.iter().find(|s| rva >= s.va && rva < s.va.wrapping_add(s.size))?;
        Some((s.raw + (rva - s.va)) as usize)
    }

    // Reads a null-terminated name at a file offset, failing when it points outside the file.
    fn cstr(&self, at: Option<usize>) -> Result<String, String> {
        let at = at.ok_or("a name points outside every section")?;
        let rest = self.b.get(at..).ok_or_else(|| format!("a name at {at:#x} is past the end"))?;
        let end = rest.iter().position(|&c| c == 0).unwrap_or(rest.len());
        Ok(rest[..end].iter().map(|&c| char::from(c)).collect())
    }
}

// Lists the DLLs an exe imports, empty when it imports none.
pub fn imports(bytes: &[u8]) -> Result<Vec<String>, String> {
    let pe = Pe::open(bytes)?;
    let rva = pe.directory(1)?;
    if rva == 0 {
        return Ok(Vec::new());
    }
    let Some(mut at) = pe.offset(rva) else { return Ok(Vec::new()) };
    let mut names = Vec::new();
    loop {
        let name = u32_at(bytes, at + 12)?;
        if name == 0 {
            break;
        }
        names.push(pe.cstr(pe.offset(name))?);
        at += 20;
    }
    Ok(names)
}

// Lists the names a DLL exports, empty when it exports none.
pub fn exports(bytes: &[u8]) -> Result<Vec<String>, String> {
    let pe = Pe::open(bytes)?;
    let rva = pe.directory(0)?;
    if rva == 0 {
        return Ok(Vec::new());
    }
    let Some(table) = pe.offset(rva) else { return Ok(Vec::new()) };
    let count = u32_at(bytes, table + 0x18)? as usize;
    let Some(names) = pe.offset(u32_at(bytes, table + 0x20)?) else { return Ok(Vec::new()) };
    (0..count).map(|i| pe.cstr(pe.offset(u32_at(bytes, names + i * 4)?))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn own_exe() -> Vec<u8> {
        std::fs::read(std::env::current_exe().unwrap()).unwrap()
    }

    #[test]
    fn the_test_exe_imports_kernel32() {
        let names = imports(&own_exe()).unwrap();
        assert!(names.iter().any(|n| n.eq_ignore_ascii_case("kernel32.dll")), "{names:?}");
    }

    #[test]
    fn a_system_dll_lists_its_exports() {
        let system = std::env::var_os("SystemRoot").map_or_else(|| r"C:\Windows".into(), std::path::PathBuf::from);
        let bytes = std::fs::read(system.join("System32").join("version.dll")).unwrap();
        assert!(exports(&bytes).unwrap().iter().any(|n| n == "GetFileVersionInfoW"));
    }

    #[test]
    fn anything_else_is_not_a_pe_image() {
        assert!(imports(b"not an exe at all, just some text padding it out to 0x40 bytes and more").is_err());
        assert!(exports(&[0u8; 8]).is_err());
    }
}

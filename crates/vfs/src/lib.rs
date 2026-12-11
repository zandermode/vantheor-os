#![no_std]

//! In-memory filesystem used as the first VANTHEOR VFS backend.
//!
//! The layout is fixed-size and allocation-free so the same code runs in the
//! kernel and in host tests. Data does not survive a reboot; a persistent
//! VANTHEOR FS backend is a separate, later component behind the same interface.

use core::fmt;

pub const MAX_NODES: usize = 32;
pub const MAX_NAME: usize = 32;
pub const MAX_PATH: usize = 128;
pub const MAX_FILE_BYTES: usize = 4096;

const NO_PARENT: u16 = u16::MAX;
const ROOT: u16 = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidPath,
    NotFound,
    Exists,
    NotDirectory,
    IsDirectory,
    NotEmpty,
    NoSpace,
    NameTooLong,
    FileTooLarge,
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Error::InvalidPath => "invalid path",
            Error::NotFound => "not found",
            Error::Exists => "already exists",
            Error::NotDirectory => "not a directory",
            Error::IsDirectory => "is a directory",
            Error::NotEmpty => "directory not empty",
            Error::NoSpace => "filesystem full",
            Error::NameTooLong => "name too long",
            Error::FileTooLarge => "file too large",
        })
    }
}

#[derive(Clone, Copy)]
struct Node {
    used: bool,
    is_dir: bool,
    parent: u16,
    name: [u8; MAX_NAME],
    name_len: u8,
    len: u32,
    data: [u8; MAX_FILE_BYTES],
}

const EMPTY_NODE: Node = Node {
    used: false,
    is_dir: false,
    parent: NO_PARENT,
    name: [0; MAX_NAME],
    name_len: 0,
    len: 0,
    data: [0; MAX_FILE_BYTES],
};

/// Directory listing entry returned by [`RamFs::list`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: [u8; MAX_NAME],
    pub name_len: usize,
    pub is_dir: bool,
    pub len: usize,
}

pub struct RamFs {
    nodes: [Node; MAX_NODES],
}

impl Default for RamFs {
    fn default() -> Self {
        Self::new()
    }
}

impl RamFs {
    pub const fn new() -> Self {
        let mut nodes = [EMPTY_NODE; MAX_NODES];
        nodes[ROOT as usize] = Node {
            used: true,
            is_dir: true,
            parent: NO_PARENT,
            name: [0; MAX_NAME],
            name_len: 1,
            len: 0,
            data: [0; MAX_FILE_BYTES],
        };
        // The root is conventionally named "/".
        nodes[ROOT as usize].name[0] = b'/';
        Self { nodes }
    }

    pub fn node_count(&self) -> usize {
        self.nodes.iter().filter(|node| node.used).count()
    }

    /// Splits an absolute path into its components.
    fn components(path: &[u8]) -> Result<Components<'_>, Error> {
        if path.is_empty() || path[0] != b'/' || path.len() > MAX_PATH {
            return Err(Error::InvalidPath);
        }
        let mut components = Components { rest: &path[1..] };
        // Reject interior empty components ("//") and trailing slashes.
        if !path[1..].is_empty() && path[path.len() - 1] == b'/' {
            return Err(Error::InvalidPath);
        }
        while let Some(component) = components.next_component() {
            if component.is_empty() || component == b"." || component == b".." {
                return Err(Error::InvalidPath);
            }
        }
        components.rest = &path[1..];
        Ok(components)
    }

    fn lookup_index(&self, path: &[u8]) -> Result<u16, Error> {
        let mut components = Self::components(path)?;
        let mut current = ROOT;
        while let Some(component) = components.next_component() {
            current = self.child(current, component)?;
            if !self.nodes[current as usize].is_dir && !components.is_last() {
                return Err(Error::NotDirectory);
            }
        }
        Ok(current)
    }

    fn child(&self, parent: u16, name: &[u8]) -> Result<u16, Error> {
        if !self.nodes[parent as usize].is_dir {
            return Err(Error::NotDirectory);
        }
        for (index, node) in self.nodes.iter().enumerate() {
            if node.used && node.parent == parent && &node.name[..node.name_len as usize] == name {
                return Ok(index as u16);
            }
        }
        Err(Error::NotFound)
    }

    fn allocate_node(&mut self, parent: u16, name: &[u8], is_dir: bool) -> Result<u16, Error> {
        if name.is_empty() || name.len() > MAX_NAME {
            return Err(Error::NameTooLong);
        }
        if !self.nodes[parent as usize].is_dir {
            return Err(Error::NotDirectory);
        }
        if self.child(parent, name).is_ok() {
            return Err(Error::Exists);
        }
        let slot = self
            .nodes
            .iter()
            .position(|node| !node.used)
            .ok_or(Error::NoSpace)?;
        let node = &mut self.nodes[slot];
        *node = EMPTY_NODE;
        node.used = true;
        node.is_dir = is_dir;
        node.parent = parent;
        node.name[..name.len()].copy_from_slice(name);
        node.name_len = name.len() as u8;
        Ok(slot as u16)
    }

    pub fn create_dir(&mut self, path: &[u8]) -> Result<(), Error> {
        let (parent_path, name) = Self::split_parts(path)?;
        let parent = self.lookup_index(parent_path)?;
        self.allocate_node(parent, name, true)?;
        Ok(())
    }

    pub fn create_file(&mut self, path: &[u8]) -> Result<(), Error> {
        let (parent_path, name) = Self::split_parts(path)?;
        let parent = self.lookup_index(parent_path)?;
        self.allocate_node(parent, name, false)?;
        Ok(())
    }

    pub fn write(&mut self, path: &[u8], bytes: &[u8]) -> Result<(), Error> {
        let index = self.lookup_index(path)?;
        let node = &mut self.nodes[index as usize];
        if node.is_dir {
            return Err(Error::IsDirectory);
        }
        if bytes.len() > MAX_FILE_BYTES {
            return Err(Error::FileTooLarge);
        }
        node.data[..bytes.len()].copy_from_slice(bytes);
        node.len = bytes.len() as u32;
        Ok(())
    }

    pub fn read(&self, path: &[u8]) -> Result<&[u8], Error> {
        let index = self.lookup_index(path)?;
        let node = &self.nodes[index as usize];
        if node.is_dir {
            return Err(Error::IsDirectory);
        }
        Ok(&node.data[..node.len as usize])
    }

    pub fn exists(&self, path: &[u8]) -> bool {
        self.lookup_index(path).is_ok()
    }

    pub fn list(&self, path: &[u8], out: &mut [Entry]) -> Result<usize, Error> {
        let index = self.lookup_index(path)?;
        if !self.nodes[index as usize].is_dir {
            return Err(Error::NotDirectory);
        }
        let mut count = 0;
        for node in &self.nodes {
            if !node.used || node.parent != index {
                continue;
            }
            if count == out.len() {
                break;
            }
            out[count] = Entry {
                name: node.name,
                name_len: node.name_len as usize,
                is_dir: node.is_dir,
                len: node.len as usize,
            };
            count += 1;
        }
        Ok(count)
    }

    pub fn remove(&mut self, path: &[u8]) -> Result<(), Error> {
        let index = self.lookup_index(path)?;
        if index == ROOT {
            return Err(Error::InvalidPath);
        }
        if self
            .nodes
            .iter()
            .any(|node| node.used && node.parent == index)
        {
            return Err(Error::NotEmpty);
        }
        self.nodes[index as usize] = EMPTY_NODE;
        Ok(())
    }
}

impl RamFs {
    fn split_parts(path: &[u8]) -> Result<(&[u8], &[u8]), Error> {
        if path.is_empty() || path[0] != b'/' || path.len() > MAX_PATH {
            return Err(Error::InvalidPath);
        }
        let marker = path
            .iter()
            .rposition(|byte| *byte == b'/')
            .ok_or(Error::InvalidPath)?;
        let name = &path[marker + 1..];
        if name.is_empty() || name.len() > MAX_NAME {
            return Err(if name.is_empty() {
                Error::InvalidPath
            } else {
                Error::NameTooLong
            });
        }
        // Reject interior empty components such as "//" or "/a//b".
        if marker > 0 && path[marker - 1] == b'/' {
            return Err(Error::InvalidPath);
        }
        let parent = if marker == 0 {
            &path[..1]
        } else {
            &path[..marker]
        };
        Ok((parent, name))
    }
}

struct Components<'a> {
    rest: &'a [u8],
}

impl<'a> Components<'a> {
    fn next_component(&mut self) -> Option<&'a [u8]> {
        if self.rest.is_empty() {
            return None;
        }
        match self.rest.iter().position(|byte| *byte == b'/') {
            Some(marker) => {
                let component = &self.rest[..marker];
                self.rest = &self.rest[marker + 1..];
                Some(component)
            }
            None => {
                let component = self.rest;
                self.rest = &[];
                Some(component)
            }
        }
    }

    fn is_last(&self) -> bool {
        self.rest.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_nested_files_and_reads_content() {
        let mut fs = RamFs::new();
        fs.create_dir(b"/etc").unwrap();
        fs.create_file(b"/etc/motd").unwrap();
        fs.write(b"/etc/motd", b"hello vantheor").unwrap();
        assert_eq!(fs.read(b"/etc/motd").unwrap(), b"hello vantheor");
        assert_eq!(fs.node_count(), 3);
    }

    #[test]
    fn rejects_duplicates_missing_parents_and_bad_paths() {
        let mut fs = RamFs::new();
        fs.create_file(b"/a").unwrap();
        assert_eq!(fs.create_file(b"/a"), Err(Error::Exists));
        assert_eq!(fs.create_file(b"/missing/b"), Err(Error::NotFound));
        for path in [
            &b""[..],
            b"relative",
            b"/a/",
            b"//a",
            b"/a//b",
            b"/./a",
            b"/../a",
        ] {
            assert_eq!(fs.create_file(path), Err(Error::InvalidPath), "{path:?}");
        }
    }

    #[test]
    fn lists_directory_entries_only() {
        let mut fs = RamFs::new();
        fs.create_dir(b"/etc").unwrap();
        fs.create_file(b"/etc/motd").unwrap();
        fs.create_file(b"/readme").unwrap();
        let mut entries = [Entry {
            name: [0; MAX_NAME],
            name_len: 0,
            is_dir: false,
            len: 0,
        }; 8];
        let count = fs.list(b"/", &mut entries).unwrap();
        assert_eq!(count, 2);
        assert_eq!(&entries[0].name[..entries[0].name_len], b"etc");
        assert!(entries[0].is_dir);
        assert_eq!(&entries[1].name[..entries[1].name_len], b"readme");
        assert!(!entries[1].is_dir);
        assert_eq!(fs.list(b"/readme", &mut entries), Err(Error::NotDirectory));
    }

    #[test]
    fn enforces_capacity_and_removal_rules() {
        let mut fs = RamFs::new();
        fs.create_dir(b"/dir").unwrap();
        fs.create_file(b"/dir/file").unwrap();
        assert_eq!(fs.remove(b"/dir"), Err(Error::NotEmpty));
        fs.remove(b"/dir/file").unwrap();
        fs.remove(b"/dir").unwrap();
        assert!(!fs.exists(b"/dir"));
        assert_eq!(fs.remove(b"/"), Err(Error::InvalidPath));
    }

    #[test]
    fn rejects_oversized_names_files_and_counts() {
        let mut fs = RamFs::new();
        let long_name = [b'a'; MAX_NAME + 1];
        assert_eq!(fs.create_file(&long_name), Err(Error::InvalidPath));
        let mut long_path = [b'a'; MAX_PATH + 1];
        long_path[0] = b'/';
        assert!(matches!(fs.create_file(&long_path), Err(_)));
        fs.create_file(b"/big").unwrap();
        let oversized = [7u8; MAX_FILE_BYTES + 1];
        assert_eq!(fs.write(b"/big", &oversized), Err(Error::FileTooLarge));
        for index in 0..MAX_NODES - 1 {
            let mut name = [b'f'; 8];
            name[0] = b'f';
            name[1] = b'0' + (index / 10) as u8;
            name[2] = b'0' + (index % 10) as u8;
            let mut path = [0u8; 16];
            path[0] = b'/';
            path[1..1 + 3].copy_from_slice(&name[..3]);
            let path = &path[..4];
            let result = fs.create_file(path);
            if result.is_err() {
                assert_eq!(result, Err(Error::NoSpace));
                break;
            }
        }
    }
}

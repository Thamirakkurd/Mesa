//! The programs that the page shows from the start. All others of Debian can be looked for.

use mesa_proto::{Program, ProgramGroup};

use crate::shape;

pub struct Entry {
    pub id: &'static str,
    pub name: &'static str,
    pub about: &'static str,
    pub group: ProgramGroup,
    /// Debian's packages. The first one has the version that is shown.
    pub packages: &'static [&'static str],
    /// The commands that lead to it. The first one shows whether it is installed.
    pub commands: &'static [&'static str],
    /// About this much, measured on an empty Debian.
    pub download_mb: u32,
    pub size_mb: u32,
}

use ProgramGroup::{Making, Maps, Office, Pictures, Sound};

const ENTRIES: &[Entry] = &[
    Entry {
        id: "bob",
        name: "Bob",
        about: "Fast 3D models, CAD and pictures",
        group: Making,
        // Built for ARM64 from upstream sources, packaged by `bob.sh`.
        packages: &["mesa-bob"],
        commands: &["bob"],
        download_mb: 1,
        size_mb: 2,
    },
    Entry {
        id: "turnip",
        name: "Graphics driver (Turnip)",
        about: "Snapdragon Vulkan and OpenGL acceleration",
        group: Making,
        // Built for ARM64 from Mesa3D sources, packaged by `turnip.sh`.
        packages: &["mesa-turnip"],
        commands: &["mesa-turnip"],
        download_mb: 3,
        size_mb: 16,
    },
    Entry {
        id: "blender",
        name: "Blender",
        about: "3D models, people and pictures",
        group: Making,
        packages: &["blender", "python3-numpy", "ca-certificates"],
        commands: &["blender", "mesa-3d"],
        download_mb: 275,
        size_mb: 1074,
    },
    Entry {
        id: "godot",
        name: "Godot",
        about: "Makes games",
        group: Making,
        // Made of what its makers publish, by `godot.sh`.
        packages: &["mesa-godot"],
        commands: &["godot", "mesa-game"],
        download_mb: 300,
        size_mb: 884,
    },
    Entry {
        id: shape::ID,
        name: "3D maker",
        about: "Turns a picture into a 3D model",
        group: Making,
        // It is no program of Linux: Mesa itself does the work, see `crate::shape`.
        packages: &[shape::COMMAND],
        commands: &[shape::COMMAND],
        download_mb: shape::MEGABYTES,
        size_mb: shape::MEGABYTES,
    },
    Entry {
        id: "openscad",
        name: "OpenSCAD",
        about: "Parts for 3D printing",
        group: Making,
        packages: &["openscad"],
        commands: &["openscad"],
        download_mb: 94,
        size_mb: 407,
    },
    Entry {
        id: "freecad",
        name: "FreeCAD",
        about: "Exact parts and machines",
        group: Making,
        packages: &["freecad"],
        commands: &["freecadcmd", "freecad"],
        download_mb: 508,
        size_mb: 2334,
    },
    Entry {
        id: "gimp",
        name: "GIMP",
        about: "Edits photos",
        group: Pictures,
        packages: &["gimp", "librsvg2-common"],
        commands: &["gimp", "gimp-console"],
        download_mb: 169,
        size_mb: 769,
    },
    Entry {
        id: "inkscape",
        name: "Inkscape",
        about: "Logos and drawings",
        group: Pictures,
        packages: &["inkscape"],
        commands: &["inkscape"],
        download_mb: 101,
        size_mb: 455,
    },
    Entry {
        id: "krita",
        name: "Krita",
        about: "Painting",
        group: Pictures,
        packages: &["krita"],
        commands: &["krita"],
        download_mb: 316,
        size_mb: 1145,
    },
    Entry {
        id: "imagemagick",
        name: "ImageMagick",
        about: "Changes many pictures at once",
        group: Pictures,
        packages: &["imagemagick"],
        commands: &["magick", "convert", "identify", "mogrify", "montage"],
        download_mb: 14,
        size_mb: 49,
    },
    Entry {
        id: "ffmpeg",
        name: "FFmpeg",
        about: "Cuts and changes videos and sound",
        group: Sound,
        packages: &["ffmpeg"],
        commands: &["ffmpeg", "ffprobe"],
        download_mb: 84,
        size_mb: 238,
    },
    Entry {
        id: "kdenlive",
        name: "Kdenlive",
        about: "Makes films from videos",
        group: Sound,
        packages: &["kdenlive"],
        commands: &["kdenlive", "melt"],
        download_mb: 379,
        size_mb: 1542,
    },
    Entry {
        id: "audacity",
        name: "Audacity",
        about: "Records and cleans sound",
        group: Sound,
        packages: &["audacity"],
        commands: &["audacity"],
        download_mb: 154,
        size_mb: 604,
    },
    Entry {
        id: "fluidsynth",
        name: "FluidSynth",
        about: "Plays music with real instruments",
        group: Sound,
        packages: &["fluidsynth", "fluid-soundfont-gm", "python3-midiutil"],
        commands: &["fluidsynth"],
        download_mb: 180,
        size_mb: 421,
    },
    Entry {
        id: "sox",
        name: "SoX",
        about: "Makes and changes sounds",
        group: Sound,
        packages: &["sox", "libsox-fmt-mp3"],
        commands: &["sox", "soxi"],
        download_mb: 10,
        size_mb: 30,
    },
    Entry {
        id: "libreoffice",
        name: "LibreOffice",
        about: "Word, Excel, PowerPoint and PDF",
        group: Office,
        packages: &[
            "libreoffice-writer",
            "libreoffice-calc",
            "libreoffice-impress",
            "libreoffice-draw",
            "python3-uno",
            "fonts-noto-core",
        ],
        commands: &["soffice", "libreoffice"],
        download_mb: 162,
        size_mb: 622,
    },
    Entry {
        id: "tesseract",
        name: "Tesseract",
        about: "Reads the text in photos and scans",
        group: Office,
        packages: &[
            "tesseract-ocr",
            "tesseract-ocr-eng",
            "tesseract-ocr-ara",
            "tesseract-ocr-kmr",
        ],
        commands: &["tesseract"],
        download_mb: 33,
        size_mb: 109,
    },
    Entry {
        id: "pandoc",
        name: "Pandoc",
        about: "Turns one kind of document into another",
        group: Office,
        packages: &["pandoc"],
        commands: &["pandoc"],
        download_mb: 31,
        size_mb: 236,
    },
    Entry {
        id: "qgis",
        name: "QGIS",
        about: "Maps, KML and coordinates",
        group: Maps,
        packages: &["qgis", "qgis-providers", "python3-qgis", "gdal-bin"],
        commands: &[
            "qgis_process",
            "qgis",
            "ogr2ogr",
            "ogrinfo",
            "gdal_translate",
            "gdalwarp",
        ],
        download_mb: 405,
        size_mb: 1716,
    },
    Entry {
        id: "kicad",
        name: "KiCad",
        about: "Circuits and circuit boards",
        group: Maps,
        packages: &["kicad"],
        commands: &["kicad-cli", "kicad"],
        download_mb: 276,
        size_mb: 1266,
    },
];

/// Programs that come from their makers, and the page that leads to the newest one: its address
/// ends with the version, such as "4.8-stable".
pub const MAKERS: [(&str, &str); 1] = [(
    "mesa-godot",
    "https://github.com/godotengine/godot-builds/releases/latest",
)];

/// Git smart-HTTP ref advertisement for Mesa's own repository: returns every release tag in one
/// fast request without hitting the unauthenticated GitHub REST API rate limit.
pub const MESA_REFS: &str =
    "https://github.com/Thamirakkurd/Mesa.git/info/refs?service=git-upload-pack";

/// Programs built by Mesa's CI and published as non-latest tagged GitHub Releases
/// (`bob-v<version>`, `turnip-v<version>`).
pub const MESA_PACKAGES: [(&str, &str); 2] = [("mesa-bob", "bob-v"), ("mesa-turnip", "turnip-v")];

impl Entry {
    pub fn program(&self) -> Program {
        Program {
            id: self.id.to_owned(),
            name: self.name.to_owned(),
            about: self.about.to_owned(),
            group: self.group,
            download_mb: self.download_mb,
            size_mb: self.size_mb,
            ..Program::default()
        }
    }
}

pub fn known() -> &'static [Entry] {
    ENTRIES
}

pub fn by_id(id: &str) -> Option<&'static Entry> {
    ENTRIES.iter().find(|entry| entry.id == id)
}

/// A single-package program can also be requested by its Debian name.
/// A package from a larger bundle is still independently installable.
pub fn program_id(name: &str) -> &str {
    ENTRIES
        .iter()
        .find(|entry| entry.packages == [name])
        .map_or(name, |entry| entry.id)
}

pub fn by_command(command: &str) -> Option<&'static Entry> {
    ENTRIES
        .iter()
        .find(|entry| entry.commands.contains(&command))
}

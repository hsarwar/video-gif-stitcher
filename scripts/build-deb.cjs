// Builds the Ubuntu package on Windows: node scripts/build-deb.cjs [folder for downloads]
// Zig links the Linux program, and unchanged, ready-made FFmpeg files go beside it.
// Needs Node 22.15+, LLVM and: rustup target add x86_64-unknown-linux-gnu

const fs = require("fs");
const os = require("os");
const path = require("path");
const zlib = require("zlib");
const crypto = require("crypto");
const { execFileSync, spawn } = require("child_process");

const NAME = "video-gif-stitcher";
const TRIPLE = "x86_64-unknown-linux-gnu";
const GLIBC = "2.28"; // The version these FFmpeg files need. Ubuntu 20.04 has 2.31.
const ZIG = {
  name: "zig-x86_64-windows-0.14.1",
  url: "https://ziglang.org/download/0.14.1/zig-x86_64-windows-0.14.1.zip",
  sha256: "554f5378228923ffd558eac35e21af020c73789d87afeabf4bfd16f2e6feed2c",
};
const FFMPEG = {
  name: "ffmpeg-n8.1.3-1018-g945159fc5b-linux64-gpl-shared-8.1",
  url: "https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/download/autobuild-2026-11-30-12-45/ffmpeg-n8.1.3-1018-g945159fc5b-linux64-gpl-shared-8.1.tar.xz",
  sha256: "e74164b65c9ea1487ace76af2c1ff7b3b1476bd4d62bd584b0fd986e0a8f3222",
};
const ZSTD = {
  [zlib.constants.ZSTD_c_compressionLevel]: 19,
  [zlib.constants.ZSTD_c_nbWorkers]: 4,
};
// Loaded while running, so the program file does not list them.
const WINDOW_LIBRARIES =
  "libegl1, libgl1, libwayland-client0, libx11-6, libx11-xcb1, libxcursor1, libxi6, libxkbcommon0, libxkbcommon-x11-0";

const repo = path.join(__dirname, "..");
const work = path.resolve(process.argv[2] || path.join(os.tmpdir(), "gif-stitcher-deb"));
const version = /^version = "(.+)"/m.exec(fs.readFileSync(path.join(repo, "Cargo.toml"), "utf8"))[1];

async function download(url, sha256) {
  const file = path.join(work, "downloads", path.basename(new URL(url).pathname));
  const hash = (data) => crypto.createHash("sha256").update(data).digest("hex");
  if (fs.existsSync(file) && hash(fs.readFileSync(file)) === sha256) return file;
  const reply = await fetch(url);
  if (!reply.ok) throw Error(`${url}: ${reply.status}`);
  const data = Buffer.from(await reply.arrayBuffer());
  if (hash(data) !== sha256) throw Error(`${url} does not match its published fingerprint`);
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, data);
  return file;
}

function extract(archive, ...only) {
  execFileSync("C:\\Windows\\System32\\tar.exe", ["-xf", archive, "-C", work, ...only], { stdio: "inherit" });
}

/// The ready-made FFmpeg files, with the library names the program asks for.
async function prepare() {
  const root = path.join(work, FFMPEG.name);
  const archive = await download(FFMPEG.url, FFMPEG.sha256);
  fs.rmSync(root, { recursive: true, force: true });
  // Skips the links between library names, which Windows may refuse to create.
  extract(archive, ...["include", "lib/*.so.*.*.*", "bin/ffmpeg", "LICENSE.txt"].map((f) => `${FFMPEG.name}/${f}`));
  const libraries = new Map();
  for (const file of fs.readdirSync(path.join(root, "lib"))) {
    const [, name, major] = /^(lib\w+\.so)\.(\d+)\./.exec(file);
    libraries.set(`${name}.${major}`, fs.readFileSync(path.join(root, "lib", file)));
    fs.renameSync(path.join(root, "lib", file), path.join(root, "lib", name));
  }
  return { root, libraries };
}

async function build(root, zig, linker) {
  const target = path.join(work, "target");
  const llvm = process.env.LIBCLANG_PATH || "C:\\Program Files\\LLVM\\bin";
  const versions = path.join(llvm, "..", "lib", "clang");
  const headers = [
    path.join(versions, fs.readdirSync(versions).sort().at(-1), "include"),
    ...["x86_64-linux-gnu", "generic-glibc", "x86-linux-any", "any-linux-any"].map((folder) =>
      path.join(path.dirname(zig), "lib", "libc", "include", folder),
    ),
  ];
  const child = spawn("cargo", ["build", "--release", "--locked", "--target", TRIPLE, "--target-dir", target], {
    cwd: repo,
    stdio: "inherit",
    env: {
      ...process.env,
      ZIG: zig,
      ZIG_TARGET: `x86_64-linux-gnu.${GLIBC}`,
      ZIG_GLOBAL_CACHE_DIR: path.join(work, "zig-cache"),
      ZIG_LOCAL_CACHE_DIR: path.join(work, "zig-cache"),
      FFMPEG_DIR: root,
      LIBCLANG_PATH: llvm,
      BINDGEN_EXTRA_CLANG_ARGS: [
        `--target=${TRIPLE} -nostdinc`,
        ...headers.map((folder) => `-isystem "${folder.replaceAll("\\", "/")}"`),
      ].join(" "),
      CC_x86_64_unknown_linux_gnu: linker,
      CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER: linker,
    },
  });
  const code = await new Promise((done) => child.on("close", done));
  if (code) throw Error("The build failed");
  const elf = fs.readFileSync(path.join(target, TRIPLE, "release", NAME));
  // Zig writes RUNPATH, which only finds the program's own libraries. RPATH also
  // finds the ones that those libraries need.
  for (const { at } of dynamicEntries(elf).filter((entry) => entry.tag === 29)) elf.writeBigUInt64LE(15n, at);
  return elf;
}

function dynamicEntries(elf) {
  const at = Number(elf.readBigUInt64LE(40));
  const sections = Array.from({ length: elf.readUInt16LE(60) }, (_, i) => {
    const head = at + i * 64;
    const long = (offset) => Number(elf.readBigUInt64LE(head + offset));
    return { type: elf.readUInt32LE(head + 4), start: long(24), size: long(32), link: elf.readUInt32LE(head + 40) };
  });
  const dynamic = sections.find((s) => s.type === 6);
  const strings = sections[dynamic.link];
  return Array.from({ length: dynamic.size / 16 }, (_, i) => {
    const at = dynamic.start + i * 16;
    const from = strings.start + Number(elf.readBigUInt64LE(at + 8));
    return { at, tag: Number(elf.readBigUInt64LE(at)), text: () => elf.toString("utf8", from, elf.indexOf(0, from)) };
  });
}

/// The libraries an ELF program needs, the newest glibc version it mentions, and where it looks.
function inspect(elf) {
  const entries = dynamicEntries(elf);
  const all = (tag) => entries.filter((entry) => entry.tag === tag).map((entry) => entry.text());
  const names = elf.toString("latin1");
  const glibc = [...names.matchAll(/GLIBC_2\.(\d+)/g)].map((m) => Number(m[1]));
  return { needed: all(1), rpath: all(15), runpath: all(29), glibc: Math.max(...glibc) };
}

/// Entries are [name, contents, mode], or [name, { link }].
function tar(entries) {
  const time = Math.floor(Date.now() / 1000);
  const blocks = [];
  const add = (name, body, mode, kind, link = "") => {
    const head = Buffer.alloc(512);
    if (Buffer.byteLength(name) > 100) throw Error(`Name too long: ${name}`);
    const octal = (value, at, length) => head.write(value.toString(8).padStart(length - 1, "0"), at);
    head.write(name);
    octal(mode, 100, 8);
    octal(0, 108, 8);
    octal(0, 116, 8);
    octal(body.length, 124, 12);
    octal(time, 136, 12);
    head.write(" ".repeat(8), 148);
    head.write(kind, 156);
    head.write(link, 157);
    head.write("ustar\0" + "00", 257);
    head.write("root", 265);
    head.write("root", 297);
    const sum = head.reduce((total, byte) => total + byte, 0);
    head.write(sum.toString(8).padStart(6, "0") + "\0 ", 148);
    blocks.push(head, body, Buffer.alloc((512 - (body.length % 512)) % 512));
  };
  const folders = new Set();
  add("./", Buffer.alloc(0), 0o755, "5");
  for (const [name, body, mode] of entries) {
    const parts = name.split("/").slice(0, -1);
    parts.forEach((_, i) => {
      const folder = `./${parts.slice(0, i + 1).join("/")}/`;
      if (!folders.has(folder)) add(folder, Buffer.alloc(0), 0o755, "5");
      folders.add(folder);
    });
    if (typeof body.link === "string") add(`./${name}`, Buffer.alloc(0), 0o777, "2", body.link);
    else add(`./${name}`, Buffer.from(body), mode || 0o644, "0");
  }
  blocks.push(Buffer.alloc(1024));
  return Buffer.concat(blocks);
}

function pack(elf, root, libraries) {
  const ffmpeg = fs.readFileSync(path.join(root, "bin", "ffmpeg"));
  for (const [name, file] of [[NAME, elf], ["ffmpeg", ffmpeg], ...libraries]) {
    const { needed, glibc, rpath, runpath } = inspect(file);
    console.log(`${name}: glibc 2.${glibc}, rpath ${rpath}, runpath ${runpath}, needs ${needed.join(" ")}`);
    const missing = needed.filter(
      (lib) => !libraries.has(lib) && !/^(lib(c|m|mvec|dl|rt|pthread|util|gcc_s)\.so|ld-linux)/.test(lib),
    );
    if (missing.length) throw Error(`${name} needs ${missing}, which is not in the package`);
    if (glibc > Number(GLIBC.split(".")[1])) throw Error(`${name} needs glibc 2.${glibc}`);
  }
  const text = (file) => fs.readFileSync(path.join(repo, file), "utf8").replaceAll("\r\n", "\n");
  const desktop = `[Desktop Entry]
Type=Application
Name=GIF Stitcher
Comment=Turn the best moments of a video into a GIF
Exec=${NAME} %f
Icon=${NAME}
Terminal=false
Categories=AudioVideo;Video;
MimeType=video/mp4;video/x-matroska;video/webm;video/quicktime;video/x-msvideo;
StartupWMClass=${NAME}
`;
  const files = [
    [`usr/bin/${NAME}`, { link: `../lib/${NAME}/bin/${NAME}` }],
    [`usr/lib/${NAME}/bin/${NAME}`, elf, 0o755],
    [`usr/lib/${NAME}/bin/ffmpeg`, ffmpeg, 0o755],
    ...[...libraries].map(([name, body]) => [`usr/lib/${NAME}/lib/${name}`, body]),
    [`usr/share/applications/${NAME}.desktop`, desktop],
    [`usr/share/doc/${NAME}/copyright`, text("LICENSE")],
    [`usr/share/doc/${NAME}/FFmpeg-LICENSE.txt`, `Unchanged files from ${FFMPEG.url}\n\n${fs.readFileSync(path.join(root, "LICENSE.txt"))}`],
    [`usr/share/icons/hicolor/128x128/apps/${NAME}.png`, fs.readFileSync(path.join(repo, "assets/splice.png"))],
  ];
  const control = `Package: ${NAME}
Version: ${version}
Architecture: amd64
Maintainer: hsarwar <hsarwar@users.noreply.github.com>
Section: video
Priority: optional
Installed-Size: ${Math.ceil(files.reduce((sum, f) => sum + (f[1].length || 0), 0) / 1024)}
Homepage: https://github.com/hsarwar/video-gif-stitcher
Depends: libc6 (>= ${GLIBC}), libgcc-s1, ${WINDOW_LIBRARIES}
Recommends: libvulkan1, mesa-vulkan-drivers, xdg-desktop-portal, xdg-utils
Description: Turn the best moments of a video into a GIF
 Cut clips on a timeline and join them into a GIF or a new video.
 Includes a command line and an MCP server for AI assistants.
`;
  const parts = [
    ["debian-binary", Buffer.from("2.0\n")],
    ["control.tar.gz", zlib.gzipSync(tar([["control", control]]))],
    ["data.tar.zst", zlib.zstdCompressSync(tar(files), { params: ZSTD })],
  ].map(([name, body]) => {
    const head = name.padEnd(16) + "0".padEnd(12) + "0".padEnd(6) + "0".padEnd(6) + "100644".padEnd(8);
    return Buffer.concat([Buffer.from(`${head}${String(body.length).padEnd(10)}\`\n`), body, Buffer.alloc(body.length % 2, "\n")]);
  });
  const deb = path.join(repo, "dist", `${NAME}_${version}_amd64.deb`);
  fs.mkdirSync(path.dirname(deb), { recursive: true });
  fs.writeFileSync(deb, Buffer.concat([Buffer.from("!<arch>\n"), ...parts]));
  console.log(`\n${deb}\n${control}`);
}

(async () => {
  const zip = await download(ZIG.url, ZIG.sha256);
  const zig = path.join(work, ZIG.name, "zig.exe");
  if (!fs.existsSync(zig)) extract(zip);
  const linker = path.join(work, "zig-linker.exe");
  execFileSync("rustc", ["-O", "-o", linker, path.join(__dirname, "zig-linker.rs")], { stdio: "inherit" });
  const { root, libraries } = await prepare();
  pack(await build(root, zig, linker), root, libraries);
})().catch((error) => {
  console.error(error.message);
  process.exit(1);
});

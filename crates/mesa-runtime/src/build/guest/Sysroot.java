import java.io.ByteArrayInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.net.URI;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;
import java.util.zip.CRC32;
import java.util.zip.Inflater;
import java.util.zip.InflaterInputStream;

/**
 * Takes only Android's own libraries for 64-bit phones out of Google's NDK: about a tenth of a file
 * of 660 MB, whose larger rest are programs for Intel computers. A zip has a list of its files at
 * its end, and the server gives any part of a file that one asks for.
 */
public class Sysroot {
    static final String FROM = "https://dl.google.com/android/repository/android-ndk-r27c-linux.zip";
    static final String LLVM = "toolchains/llvm/prebuilt/linux-x86_64/";
    /** What lies closer together than this comes in one piece. */
    static final int GAP = 256 * 1024;
    static final int MOST = 32 * 1024 * 1024;

    record Entry(String name, long at, long packed, long size, int method, long crc, boolean isLink) {}

    static final HttpClient HTTP =
            HttpClient.newBuilder().followRedirects(HttpClient.Redirect.NORMAL).build();

    public static void main(String[] args) throws Exception {
        Path to = Path.of(args[0]);
        HttpRequest head = HttpRequest.newBuilder(URI.create(FROM))
                .method("HEAD", HttpRequest.BodyPublishers.noBody()).build();
        long size = HTTP.send(head, HttpResponse.BodyHandlers.discarding())
                .headers().firstValueAsLong("content-length").orElseThrow();
        List<Entry> wanted = new ArrayList<>();
        for (Entry entry : list(size)) {
            if (place(entry.name) != null && !entry.name.endsWith("/")) {
                wanted.add(entry);
            }
        }
        if (wanted.size() < 1000) {
            throw new IOException("only " + wanted.size() + " files");
        }
        wanted.sort((a, b) -> Long.compare(a.at, b.at));
        long bytes = 0;
        for (int first = 0; first < wanted.size(); ) {
            long from = wanted.get(first).at;
            int next = first;
            long end = from;
            while (next < wanted.size()
                    && wanted.get(next).at - end < GAP
                    && end(wanted.get(next)) - from < MOST) {
                end = end(wanted.get(next));
                next++;
            }
            if (next == first) {
                end = end(wanted.get(next));
                next++;
            }
            byte[] piece = part(from, Math.min(end, size) - 1);
            bytes += piece.length;
            for (Entry entry : wanted.subList(first, next)) {
                unpack(entry, piece, (int) (entry.at - from), to);
            }
            first = next;
        }
        System.out.println(wanted.size() + " files, " + bytes / 1_000_000 + " MB downloaded");
    }

    /** Where a file of the NDK goes, or nothing if it is not needed. */
    static String place(String name) {
        int at = name.indexOf(LLVM);
        if (at < 0) {
            return null;
        }
        String rest = name.substring(at + LLVM.length());
        String include = "sysroot/usr/include/";
        if (rest.startsWith(include)) {
            String first = rest.substring(include.length()).split("/")[0];
            boolean isOther = first.endsWith("-linux-android") || first.endsWith("-linux-androideabi");
            return isOther && !first.startsWith("aarch64") ? null : rest;
        }
        if (rest.startsWith("sysroot/usr/lib/aarch64-linux-android/")) {
            return rest;
        }
        String own = "lib/clang/18/lib/linux/";
        if (rest.startsWith(own)) {
            String file = rest.substring(own.length());
            boolean isBase = file.equals("libclang_rt.builtins-aarch64-android.a");
            return isBase || file.startsWith("aarch64/") ? "clang/lib/linux/" + file : null;
        }
        return null;
    }

    /** The head of a file is a little longer than what the list says about it. */
    static long end(Entry entry) {
        return entry.at + 30 + entry.name.length() + 512 + entry.packed;
    }

    static byte[] part(long from, long to) throws Exception {
        HttpRequest ask = HttpRequest.newBuilder(URI.create(FROM))
                .header("Range", "bytes=" + from + "-" + to).build();
        for (int tries = 0; ; tries++) {
            try {
                HttpResponse<byte[]> reply = HTTP.send(ask, HttpResponse.BodyHandlers.ofByteArray());
                if (reply.statusCode() == 206 && reply.body().length == to - from + 1) {
                    return reply.body();
                }
                throw new IOException("answer " + reply.statusCode());
            } catch (IOException problem) {
                if (tries == 4) {
                    throw problem;
                }
                Thread.sleep(2000L * (tries + 1));
            }
        }
    }

    static List<Entry> list(long size) throws Exception {
        long from = Math.max(0, size - 66_000);
        ByteBuffer tail = ByteBuffer.wrap(part(from, size - 1)).order(ByteOrder.LITTLE_ENDIAN);
        int at = tail.capacity() - 22;
        while (tail.getInt(at) != 0x06054b50) {
            at--;
        }
        long length = Integer.toUnsignedLong(tail.getInt(at + 12));
        long start = Integer.toUnsignedLong(tail.getInt(at + 16));
        ByteBuffer all = ByteBuffer.wrap(part(start, start + length - 1)).order(ByteOrder.LITTLE_ENDIAN);
        List<Entry> found = new ArrayList<>();
        for (int here = 0; here + 46 <= all.capacity() && all.getInt(here) == 0x02014b50; ) {
            int name = Short.toUnsignedInt(all.getShort(here + 28));
            int extra = Short.toUnsignedInt(all.getShort(here + 30));
            int note = Short.toUnsignedInt(all.getShort(here + 32));
            int kind = all.getInt(here + 38) >>> 28;
            found.add(new Entry(
                    new String(all.array(), here + 46, name, StandardCharsets.UTF_8),
                    Integer.toUnsignedLong(all.getInt(here + 42)),
                    Integer.toUnsignedLong(all.getInt(here + 20)),
                    Integer.toUnsignedLong(all.getInt(here + 24)),
                    all.getShort(here + 10),
                    Integer.toUnsignedLong(all.getInt(here + 16)),
                    kind == 0xA));
            here += 46 + name + extra + note;
        }
        return found;
    }

    static void unpack(Entry entry, byte[] piece, int at, Path to) throws IOException {
        ByteBuffer head = ByteBuffer.wrap(piece).order(ByteOrder.LITTLE_ENDIAN);
        int name = Short.toUnsignedInt(head.getShort(at + 26));
        int extra = Short.toUnsignedInt(head.getShort(at + 28));
        InputStream packed = new ByteArrayInputStream(piece, at + 30 + name + extra, (int) entry.packed);
        InputStream plain = entry.method == 0 ? packed : new InflaterInputStream(packed, new Inflater(true));
        byte[] bytes = plain.readNBytes((int) entry.size);
        CRC32 sum = new CRC32();
        sum.update(bytes);
        if (sum.getValue() != entry.crc) {
            throw new IOException(entry.name + " is broken");
        }
        Path file = to.resolve(place(entry.name)).normalize();
        if (!file.startsWith(to)) {
            throw new IOException(entry.name + " leads out of the folder");
        }
        Files.createDirectories(file.getParent());
        Files.deleteIfExists(file);
        if (entry.isLink) {
            Files.createSymbolicLink(file, Path.of(new String(bytes, StandardCharsets.UTF_8)));
        } else {
            Files.write(file, bytes);
        }
    }
}

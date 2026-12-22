package com.thamir.mesa.driver;

import android.os.SystemClock;
import android.system.Os;
import android.system.OsConstants;

import java.io.ByteArrayOutputStream;
import java.io.DataOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.lang.reflect.Field;
import java.nio.charset.StandardCharsets;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

/**
 * One command run as the shell user.
 *
 * <p>Shizuku's own shell needs a new process for each connection and may mix up output
 * and errors. The driver already runs as the shell user, so it runs commands itself.
 */
final class ShellCommand {
    /** Most output kept of one command (16 MiB). */
    private static final int MAX_OUTPUT_BYTES = 16 * 1024 * 1024;
    /** How often to look for a request to stop. */
    private static final long POLL_MS = 25;
    /** Wait for the last output. A program left in the background may never close it. */
    private static final long DRAIN_MS = 300;

    private ShellCommand() {
    }

    /**
     * Run a command and answer {@code EXIT <code> <output bytes> <error bytes>}, then
     * both of them. Anything sent on {@code control} meanwhile stops the command.
     */
    static void run(String command, long limitMs, InputStream control, DataOutputStream answer)
            throws Exception {
        // In a session of its own, so that everything it starts can be stopped with it.
        ProcessBuilder builder = new ProcessBuilder("setsid", "sh", "-c", command);
        // The driver's secret and classes are not for the programs it starts.
        builder.environment().remove("MESA_DRIVER_TOKEN");
        builder.environment().remove("CLASSPATH");
        Process process = builder.start();
        process.getOutputStream().close();
        Drain output = new Drain(process.getInputStream());
        Drain errors = new Drain(process.getErrorStream());
        CountDownLatch ended = new CountDownLatch(1);
        start(() -> {
            process.waitFor();
            ended.countDown();
        });
        long deadline = SystemClock.uptimeMillis() + limitMs;
        while (!ended.await(POLL_MS, TimeUnit.MILLISECONDS)) {
            boolean stopped = control.available() > 0;
            if (stopped || SystemClock.uptimeMillis() >= deadline) {
                kill(process);
                throw new IOException(stopped ? "stopped" : "timed out");
            }
        }
        output.finish();
        errors.finish();
        byte[] out = output.bytes();
        byte[] err = errors.bytes();
        String header = "EXIT " + process.exitValue() + " " + out.length + " " + err.length + "\n";
        answer.write(header.getBytes(StandardCharsets.UTF_8));
        answer.write(out);
        answer.write(err);
        answer.flush();
    }

    private static void kill(Process process) {
        try {
            Field pid = process.getClass().getDeclaredField("pid");
            pid.setAccessible(true);
            Os.kill(-pid.getInt(process), OsConstants.SIGKILL);
        } catch (Exception ignored) {
            // Then at least the shell itself ends.
        }
        process.destroyForcibly();
    }

    private interface Job {
        void run() throws Exception;
    }

    private static Thread start(Job job) {
        Thread worker = new Thread(() -> {
            try {
                job.run();
            } catch (Exception ignored) {
                // The program has ended.
            }
        }, "mesa-driver-shell");
        worker.setDaemon(true);
        worker.start();
        return worker;
    }

    /** Reads one stream of a program as it is written, so that the program never waits. */
    private static final class Drain {
        private final ByteArrayOutputStream kept = new ByteArrayOutputStream();
        private final Thread reader;
        private boolean tooMuch;

        Drain(InputStream from) {
            reader = start(() -> {
                byte[] part = new byte[16 * 1024];
                int length;
                while ((length = from.read(part)) != -1) {
                    keep(part, length);
                }
            });
        }

        private synchronized void keep(byte[] part, int length) {
            tooMuch |= kept.size() + length > MAX_OUTPUT_BYTES;
            if (!tooMuch) {
                kept.write(part, 0, length);
            }
        }

        void finish() throws InterruptedException {
            reader.join(DRAIN_MS);
        }

        synchronized byte[] bytes() throws IOException {
            if (tooMuch) {
                throw new IOException("the output is too large");
            }
            return kept.toByteArray();
        }
    }
}

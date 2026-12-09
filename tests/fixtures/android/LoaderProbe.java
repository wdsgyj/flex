package dev.flex.probe;

/** Loaded by a test ClassLoader deliberately unable to resolve NativeBridge. */
public final class LoaderProbe {
    public static void load(String path) { System.load(path); }
}

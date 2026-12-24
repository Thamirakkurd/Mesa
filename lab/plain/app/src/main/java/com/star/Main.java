package com.star;
public class Main extends android.app.Activity {
    static { System.loadLibrary("star_core"); }
    static native int add(int one, int other);
    @Override protected void onCreate(android.os.Bundle state) {
        super.onCreate(state);
        android.widget.TextView view = new android.widget.TextView(this);
        view.setText("From Rust: " + add(40, 2));
        view.setTextSize(40);
        setContentView(view);
    }
}

//! Small Android apps, drawn from their Kotlin code and used like a person uses them.

mod common;

use common::{page, tap, write};
use mesa_draw::{AndroidApp, App};

const BUILD: &str = "plugins { id(\"com.android.application\") }\n";

fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("folder");
    write(dir.path(), "app/build.gradle.kts", BUILD);
    for (path, text) in files {
        write(dir.path(), &format!("app/src/main/{path}"), text);
    }
    dir
}

/// Let the app do what it does a moment later.
fn wait(app: &mut App, now: &mut u64) {
    *now += 1000;
    app.set_time(*now);
}

const NOTES: &str = r#"
package org.example.notes

import androidx.compose.material3.*
import androidx.compose.runtime.*
import kotlinx.coroutines.flow.*

data class Note(val id: Int, val title: String, val done: Boolean = false)

sealed interface Page {
    data object List : Page
    data class One(val id: Int) : Page
}

class NotesModel : ViewModel() {
    private val _notes = MutableStateFlow(listOf(Note(1, "Milk"), Note(2, "Bread")))
    val notes = _notes.asStateFlow()
    val open = notes.map { all -> all.count { !it.done } }
        .stateIn(viewModelScope, SharingStarted.Eagerly, 0)

    fun finish(id: Int) = _notes.update { all ->
        all.map { if (it.id == id) it.copy(done = true) else it }
    }
}

class MainActivity : ComponentActivity() {
    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        setContent { MaterialTheme { Notes() } }
    }
}

@Composable
fun Notes(model: NotesModel = viewModel()) {
    val notes by model.notes.collectAsState()
    val open by model.open.collectAsState()
    var page by remember { mutableStateOf<Page>(Page.List) }
    BackHandler(enabled = page != Page.List) { page = Page.List }
    Scaffold(topBar = { TopAppBar(title = { Text(stringResource(R.string.title)) }) }) { edges ->
        when (val now = page) {
            is Page.List -> LazyColumn(Modifier.padding(edges)) {
                item { Text("$open to do") }
                items(notes, key = { it.id }) { note ->
                    ListItem(
                        headlineContent = { Text(note.title.uppercase()) },
                        modifier = Modifier.clickable { page = Page.One(note.id) },
                    )
                }
            }
            is Page.One -> OneNote(notes.first { it.id == now.id }) { model.finish(now.id) }
        }
    }
}

@Composable
private fun OneNote(note: Note, onDone: () -> Unit) {
    var asks by rememberSaveable { mutableStateOf(false) }
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Text("Note ${note.id}: ${if (note.done) "done" else "open"}")
        Button(onClick = { asks = true }) { Text("Finish") }
    }
    if (asks) {
        AlertDialog(
            onDismissRequest = { asks = false },
            title = { Text("Really?") },
            confirmButton = { TextButton({ onDone(); asks = false }) { Text("Yes") } },
        )
    }
}
"#;

const NAMES: &str = "<resources><string name=\"title\">My notes</string></resources>";

#[test]
fn an_app_with_compose_works_like_on_the_phone() {
    let dir = project(&[
        ("java/org/example/notes/Main.kt", NOTES),
        ("res/values/strings.xml", NAMES),
    ]);
    let mut app = App::open(dir.path()).expect("an app");
    assert!(app.unclear.is_empty(), "{:?}", app.unclear);
    let first = page(&mut app);
    for words in ["My notes", ">2 to do<", ">MILK<", ">BREAD<"] {
        assert!(first.contains(words), "{words} in {first}");
    }
    // The other page, a question, and what the answer changes on both pages.
    tap(&mut app, "BREAD");
    assert!(page(&mut app).contains("Note 2: open"));
    tap(&mut app, ">Finish<");
    assert!(page(&mut app).contains("Really?"));
    tap(&mut app, ">Yes<");
    let after = page(&mut app);
    assert!(
        after.contains("Note 2: done") && !after.contains("Really?"),
        "{after}"
    );
    assert!(app.go_back());
    assert!(page(&mut app).contains(">1 to do<"));
    assert!(!app.go_back(), "there is nothing before the first page");
}

#[test]
fn going_back_first_closes_what_lies_on_top() {
    let dir = project(&[("java/org/example/notes/Main.kt", NOTES)]);
    let mut app = App::open(dir.path()).expect("an app");
    page(&mut app);
    tap(&mut app, "MILK");
    page(&mut app);
    tap(&mut app, ">Finish<");
    assert!(page(&mut app).contains("Really?"));
    assert!(app.go_back());
    let after = page(&mut app);
    assert!(
        after.contains("Note 1: open") && !after.contains("Really?"),
        "{after}"
    );
}

#[test]
fn a_change_of_compose_code_shows_on_the_same_page() {
    let dir = project(&[("java/org/example/notes/Main.kt", NOTES)]);
    let mut app = App::open(dir.path()).expect("an app");
    page(&mut app);
    tap(&mut app, "BREAD");
    page(&mut app);
    let changed = NOTES.replace("Note ${note.id}: ", "Number ${note.id} is ");
    write(
        dir.path(),
        "app/src/main/java/org/example/notes/Main.kt",
        &changed,
    );
    assert!(app.refresh());
    assert!(page(&mut app).contains("Number 2 is open"));
}

const TASKS: &str = r##"
package org.example.tasks

import android.graphics.*
import android.widget.*

object Look {
    private fun kept(context: Context) = context.getSharedPreferences("look", Context.MODE_PRIVATE)
    fun isLarge(context: Context) = kept(context).getBoolean("large", false)
    fun setLarge(context: Context, large: Boolean) =
        kept(context).edit().putBoolean("large", large).apply()
}

class Line(context: Context) : View(context) {
    private val ink = Paint().apply { style = Paint.Style.STROKE; strokeWidth = 6f }

    override fun onDraw(canvas: Canvas) {
        ink.color = Color.parseColor("#FF0000")
        canvas.drawLine(0f, height / 2f, width.toFloat(), height / 2f, ink)
    }
}

class TaskAdapter(private val tasks: List<String>, private val onTap: (String) -> Unit) :
    RecyclerView.Adapter<TaskAdapter.Row>() {
    class Row(view: View) : RecyclerView.ViewHolder(view) {
        val name: TextView = view.findViewById(R.id.name)
    }

    override fun onCreateViewHolder(parent: ViewGroup, type: Int) =
        Row(LayoutInflater.from(parent.context).inflate(R.layout.row, parent, false))

    override fun getItemCount() = tasks.size

    override fun onBindViewHolder(row: Row, at: Int) {
        row.name.text = tasks[at]
        row.itemView.setOnClickListener { onTap(tasks[at]) }
    }
}

class MainActivity : AppCompatActivity() {
    private lateinit var more: LinearLayout

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        setContentView(R.layout.main)
        findViewById<RecyclerView>(R.id.tasks).adapter = TaskAdapter(listOf("Wash", "Cook")) { name ->
            AlertDialog.Builder(this)
                .setTitle("Task: $name")
                .setPositiveButton("Fine", null)
                .show()
        }
        more = findViewById(R.id.more)
        findViewById<Button>(R.id.settings).setOnClickListener { showSettings() }
    }

    private fun showSettings() {
        more.removeAllViews()
        more.addView(TextView(this).apply {
            text = if (Look.isLarge(this@MainActivity)) "Large letters" else "Small letters"
            textSize = if (Look.isLarge(this@MainActivity)) 30f else 15f
        })
        more.addView(Button(this).apply {
            text = "Other size"
            setOnClickListener {
                Look.setLarge(this@MainActivity, !Look.isLarge(this@MainActivity))
                showSettings()
            }
        })
        more.addView(Line(this), LinearLayout.LayoutParams(300, 60))
        more.visibility = View.VISIBLE
    }

    override fun onBackPressed() {
        if (more.visibility == View.VISIBLE) more.visibility = View.GONE else super.onBackPressed()
    }
}
"##;

const MAIN: &str = r##"
<LinearLayout xmlns:android="http://schemas.android.com/apk/res/android"
    android:layout_width="match_parent" android:layout_height="match_parent"
    android:orientation="vertical">
    <TextView android:layout_width="match_parent" android:layout_height="wrap_content"
        android:text="@string/title" android:textColor="#123456" />
    <androidx.recyclerview.widget.RecyclerView android:id="@+id/tasks"
        android:layout_width="match_parent" android:layout_height="0dp" android:layout_weight="1" />
    <Button android:id="@+id/settings" android:layout_width="wrap_content"
        android:layout_height="wrap_content" android:text="Settings" />
    <LinearLayout android:id="@+id/more" android:layout_width="match_parent"
        android:layout_height="wrap_content" android:orientation="vertical"
        android:visibility="gone" />
</LinearLayout>
"##;

const ROW: &str = r##"
<TextView xmlns:android="http://schemas.android.com/apk/res/android" android:id="@+id/name"
    android:layout_width="match_parent" android:layout_height="48dp" />
"##;

fn tasks() -> tempfile::TempDir {
    project(&[
        ("java/org/example/tasks/Main.kt", TASKS),
        ("res/layout/main.xml", MAIN),
        ("res/layout/row.xml", ROW),
        (
            "res/values/strings.xml",
            "<resources><string name=\"title\">Tasks</string></resources>",
        ),
    ])
}

#[test]
fn an_app_with_views_works_like_on_the_phone() {
    let dir = tasks();
    let mut app = App::open(dir.path()).expect("an app");
    assert!(app.unclear.is_empty(), "{:?}", app.unclear);
    let mut now = 0;
    let first = page(&mut app);
    for words in [">Tasks<", "color:#123456", ">Wash<", ">Cook<", "Settings"] {
        assert!(first.contains(words), "{words} in {first}");
    }
    tap(&mut app, ">Cook<");
    assert!(page(&mut app).contains("Task: Cook"));
    tap(&mut app, ">Fine<");
    wait(&mut app, &mut now);
    assert!(!page(&mut app).contains("Task: Cook"));
    // A setting stays, and the app can go back once.
    tap(&mut app, ">Settings<");
    assert!(page(&mut app).contains("Small letters"));
    tap(&mut app, ">Other size<");
    let large = page(&mut app);
    assert!(
        large.contains("Large letters") && large.contains("font-size:30px"),
        "{large}"
    );
    assert!(large.contains("stroke=\"#ff0000\""), "{large}");
    assert!(app.go_back());
    assert!(!page(&mut app).contains("Large letters"));
    tap(&mut app, ">Settings<");
    assert!(page(&mut app).contains("Large letters"));
}

#[test]
fn a_change_of_views_leads_back_to_the_same_page() {
    let dir = tasks();
    let path = "app/src/main/java/org/example/tasks/Main.kt";
    let mut app = App::open(dir.path()).expect("an app");
    app.set_time(500);
    page(&mut app);
    tap(&mut app, ">Settings<");
    page(&mut app);
    tap(&mut app, ">Other size<");
    page(&mut app);
    let changed = TASKS.replace("\"Large letters\"", "\"Big letters\"");
    write(dir.path(), path, &changed);
    assert!(app.refresh());
    assert!(page(&mut app).contains("Big letters"));
    // While a file is only half written there is nothing to go back to. Then there is again.
    write(dir.path(), path, "package org.example.tasks\n");
    assert!(app.refresh());
    page(&mut app);
    write(dir.path(), path, TASKS);
    assert!(app.refresh());
    assert!(page(&mut app).contains("Large letters"));
}

#[test]
fn an_app_can_go_from_right_to_left() {
    let dir = project(&[(
        "java/org/example/rtl/Main.kt",
        r#"
package org.example.rtl

class MainActivity : ComponentActivity() {
    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        setContent {
            CompositionLocalProvider(LocalLayoutDirection provides LayoutDirection.Rtl) {
                Row(Modifier.padding(start = 20.dp)) {
                    Icon(Icons.AutoMirrored.Filled.ArrowBack, "Back")
                    Text("سڵاو")
                }
            }
        }
    }
}
"#,
    )]);
    let mut app = App::open(dir.path()).expect("an app");
    let page = page(&mut app);
    assert!(
        page.contains("dir=\"rtl\"") && page.contains("سڵاو"),
        "{page}"
    );
    assert!(
        page.contains("padding:0px 20px 0px 0px") && page.contains(" turns\""),
        "{page}"
    );
    // The sign needs its font, which nothing on a page before it needed.
    assert!(app.is_restyled());
    let styles = app.styles();
    assert!(styles.contains("@font-face") && !app.is_restyled());
}

#[test]
fn a_dialog_can_have_its_own_look_and_place() {
    let dir = project(&[(
        "java/org/example/ask/Main.kt",
        r##"
package org.example.ask

class MainActivity : AppCompatActivity() {
    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        setContentView(LinearLayout(this))
        val head = TextView(this).apply { text = "%02d:%02d".format(Locale.US, 8, 5) }
        val dialog = AlertDialog.Builder(this).setCustomTitle(head).setMessage("Stay?")
            .setPositiveButton("Yes", null).setNegativeButton("No", null).create()
        dialog.setOnShowListener {
            val card = GradientDrawable().apply { setColor(Color.parseColor("#ABCDEF")) }
            dialog.window?.let { window ->
                window.setBackgroundDrawable(InsetDrawable(card, 30, 0, 30, 30))
                window.setGravity(Gravity.BOTTOM or Gravity.CENTER_HORIZONTAL)
            }
            dialog.findViewById<TextView>(android.R.id.message)?.textSize = 21f
            val yes = dialog.getButton(AlertDialog.BUTTON_POSITIVE)
            (yes.layoutParams as? ViewGroup.MarginLayoutParams)?.let { it.marginStart = 24 }
        }
        dialog.show()
    }
}
"##,
    )]);
    let mut app = App::open(dir.path()).expect("an app");
    let shown = page(&mut app);
    for words in [
        "above dialog own low",
        ">08:05<",
        "background:#abcdef",
        "padding:0px 10px 10px 10px",
        "font-size:21px",
        "padding:0px 0px 0px 8px",
    ] {
        assert!(shown.contains(words), "{words} in {shown}");
    }
    tap(&mut app, ">No<");
    assert!(!page(&mut app).contains("Stay?"));
}

#[test]
fn a_finger_is_felt_by_everything_around_it() {
    let dir = project(&[(
        "java/org/example/bars/Main.kt",
        r#"
package org.example.bars

class MainActivity : ComponentActivity() {
    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        setContent { Page() }
    }
}

@Composable
fun follow(told: (Float) -> Unit) = remember {
    object : NestedScrollConnection {
        override fun onPreScroll(available: Offset, source: NestedScrollSource): Offset {
            told(available.y)
            return Offset.Zero
        }
    }
}

@Composable
fun Page() {
    var bar by remember { mutableStateOf(true) }
    var way by remember { mutableStateOf("still") }
    Column(Modifier.nestedScroll(follow { bar = it > 0f })) {
        Column(Modifier.nestedScroll(follow { way = if (it > 0f) "down" else "up" })) { Text("List $way") }
        if (bar) Text("Bar")
    }
}
"#,
    )]);
    let mut app = App::open(dir.path()).expect("an app");
    let first = page(&mut app);
    let numbers = first.match_indices("data-on-change=\"").map(|(at, name)| {
        let number = first[at + name.len()..].split('"').next();
        number
            .and_then(|number| number.parse().ok())
            .expect("number")
    });
    let mut inner: Vec<usize> = numbers.collect();
    inner.reverse();
    assert_eq!(inner.len(), 2);
    app.act(&inner, "-30");
    let up = page(&mut app);
    assert!(up.contains("List up") && !up.contains(">Bar<"), "{up}");
    // The same after the code has changed.
    let path = dir
        .path()
        .join("app/src/main/java/org/example/bars/Main.kt");
    let code = std::fs::read_to_string(&path)
        .expect("code")
        .replace("\"List", "\"All");
    std::fs::write(&path, code).expect("write");
    assert!(app.refresh());
    let new = page(&mut app);
    assert!(new.contains("All up") && !new.contains(">Bar<"), "{new}");
}

#[test]
fn a_page_is_new_only_when_something_has_changed() {
    let dir = project(&[(
        "java/org/example/clock/Main.kt",
        r#"
package org.example.clock

class MainActivity : ComponentActivity() {
    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        setContent { Page() }
    }
}

@Composable
fun Page() {
    var seconds by remember { mutableIntStateOf(0) }
    LaunchedEffect(Unit) {
        var looks = 0
        while (true) {
            delay(100)
            looks++
            if (looks % 5 == 0) seconds++
        }
    }
    Canvas(Modifier.size(40.dp)) {
        drawCircle(Brush.linearGradient(listOf(Color.Red, Color.Blue)))
    }
    Text("Second $seconds")
}
"#,
    )]);
    let mut app = App::open(dir.path()).expect("an app");
    let mut pages = Vec::new();
    for step in 0..10 {
        app.set_time(step * 100);
        pages.push(app.page());
        assert!(app.next_due().is_some());
    }
    assert!(
        pages[0].contains("url(#g") && pages[0].contains("Second 0"),
        "{}",
        pages[0]
    );
    assert_eq!(pages[0], pages[4]);
    assert!(pages[9].contains("Second 1"), "{}", pages[9]);
    pages.dedup();
    assert_eq!(pages.len(), 2);
}

#[test]
fn an_app_says_its_name_and_shows_its_icon() {
    let without_screen = "<manifest><application android:label=\"Part\"/></manifest>";
    let part = project(&[("java/a.kt", ""), ("AndroidManifest.xml", without_screen)]);
    assert!(AndroidApp::read(part.path()).is_none());

    let manifest = r#"<manifest><application android:label="@string/app_name"
        android:icon="@drawable/logo"><activity android:name=".Main"><intent-filter>
        <category android:name="android.intent.category.LAUNCHER"/>
        </intent-filter></activity></application></manifest>"#;
    let values = "<resources><string name=\"app_name\">Bread &amp; Butter</string>\
        <color name=\"back\">#112233</color></resources>";
    let files = [
        ("java/a.kt", ""),
        ("AndroidManifest.xml", manifest),
        ("res/values/strings.xml", values),
        ("res/drawable-nodpi/logo.png", "not a real one"),
    ];
    let plain = project(&files);
    let app = AndroidApp::read(plain.path()).expect("an app");
    assert_eq!(app.name, "Bread & Butter");
    assert_eq!(app.module, plain.path().join("app"));
    assert!(app.icon.expect("an icon").starts_with("data:image/png"));

    // One in layers is cut out of their middle, as the phone does.
    let layers = "<adaptive-icon><background android:drawable=\"@color/back\"/>\
        <foreground android:drawable=\"@drawable/front\"/></adaptive-icon>";
    let front = "<vector android:viewportWidth=\"24\" android:viewportHeight=\"24\">\
        <path android:fillColor=\"#ffffff\" android:pathData=\"M1,1h9v9z\"/></vector>";
    let newer = [
        ("res/drawable-v26/logo.xml", layers),
        ("res/drawable/front.xml", front),
    ];
    let layered = project(&[&files[..], &newer].concat());
    let app = AndroidApp::read(layered.path()).expect("an app");
    assert!(app.icon.expect("an icon").starts_with("data:image/svg+xml"));
}

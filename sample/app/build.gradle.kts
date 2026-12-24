plugins { id("com.android.application"); id("org.jetbrains.kotlin.plugin.compose") }
android {
    namespace = "com.example.like"
    compileSdk = 36
    defaultConfig { applicationId = "com.example.like"; minSdk = 26; targetSdk = 36; versionCode = 1; versionName = "1"; ndk { abiFilters += listOf("arm64-v8a") } }
    buildFeatures { compose = true; buildConfig = true }
    compileOptions { sourceCompatibility = JavaVersion.VERSION_17; targetCompatibility = JavaVersion.VERSION_17 }
}
dependencies {
    implementation(platform("androidx.compose:compose-bom:2025.01.00"))
    implementation("androidx.compose.material3:material3")
    implementation("androidx.activity:activity-compose:1.10.0")
}

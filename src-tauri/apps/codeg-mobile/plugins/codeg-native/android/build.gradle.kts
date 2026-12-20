plugins {
    id("com.android.library")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "app.codeg.nativeshell"
    compileSdk = 36

    defaultConfig {
        // The app's own (`tauri.conf.json`): the push decryption uses
        // `java.util.Base64`.
        minSdk = 30
        consumerProguardFiles("proguard-rules.pro")
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_1_8
        targetCompatibility = JavaVersion.VERSION_1_8
    }
    kotlinOptions {
        jvmTarget = "1.8"
    }
}

dependencies {
    implementation("androidx.core:core-ktx:1.9.0")
    implementation("androidx.appcompat:appcompat:1.6.0")
    // Custom Tabs for signing in to SpaceRing (`authenticate`).
    implementation("androidx.browser:browser:1.8.0")
    // Push notifications (`CodegMessagingService`): Firebase Cloud
    // Messaging, and Google Play services' availability check.
    implementation(platform("com.google.firebase:firebase-bom:35.3.0"))
    implementation("com.google.firebase:firebase-messaging")
    implementation("com.google.firebase:firebase-common")
    implementation("com.google.android.gms:play-services-base:18.7.2")
    implementation(project(":tauri-android"))
    // The push decryption against the vectors the Rust and Swift tests
    // open too (`src/test`); org.json for real, not Android's stubs.
    testImplementation("junit:junit:4.13.2")
    testImplementation("org.json:json:20250517")
}

// `apps/codeg-mobile/push-vectors.json`, for the decryption tests.
tasks.withType<Test>().configureEach {
    systemProperty("codeg.pushVectors", file("../../../push-vectors.json").absolutePath)
}

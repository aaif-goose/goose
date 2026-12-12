plugins {
    id("com.android.library") version "9.1.0"
}

val bindingsDir = providers.environmentVariable("CARGO_TARGET_DIR")
    .orElse("../../../../../target")
    .map { file("$it/android-bindings") }
    .get()

android {
    namespace = "org.oi_kit.smoke"
    compileSdk = 35

    defaultConfig {
        minSdk = 26
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
        ndk { abiFilters += "arm64-v8a" }
    }

    sourceSets["main"].kotlin.srcDir(bindingsDir.resolve("kotlin"))
    sourceSets["main"].jniLibs.srcDir(bindingsDir.resolve("jniLibs"))
}

dependencies {
    implementation("net.java.dev.jna:jna:5.18.1@aar")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-core:1.10.2")
    androidTestImplementation("androidx.test.ext:junit:1.2.1")
    androidTestImplementation("androidx.test:runner:1.6.2")
}

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

// Written by android/build.sh: native libraries and generated Kotlin bindings
val rust = layout.buildDirectory.dir("rust").get().asFile

// The version of everything is in Cargo.toml
val version = Regex("^version = \"(\\d+)\\.(\\d+)\\.(\\d+)\"$", RegexOption.MULTILINE)
    .find(rootDir.resolveSibling("Cargo.toml").readText())!!.destructured.toList().map(String::toInt)

android {
    namespace = "lt.meshy.app"
    compileSdk = 35
    buildToolsVersion = "35.0.1"
    ndkVersion = "26.3.11579264"
    defaultConfig {
        applicationId = "lt.meshy.app"
        minSdk = 28
        targetSdk = 35
        // Has to grow with every release
        versionCode = version[0] * 1_000_000 + version[1] * 1_000 + version[2]
        versionName = version.joinToString(".")
        // JNA comes for more, and the app could then be installed where our library is missing
        ndk { abiFilters += setOf("arm64-v8a", "armeabi-v7a", "x86_64") }
    }
    // In the repository, so that a debug build from anywhere can update any other. It protects
    // nothing: releases have a different, secret key.
    signingConfigs["debug"].storeFile = rootDir.resolve("debug.keystore")
    buildTypes["debug"].apply {
        // Can be installed next to the release, as a separate node
        applicationIdSuffix = ".debug"
        versionNameSuffix = "-debug"
    }
    sourceSets["main"].apply {
        jniLibs.srcDir(rust.resolve("jniLibs"))
        java.srcDir(rust.resolve("kotlin"))
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions { jvmTarget = "17" }
    // Tests can throw exceptions of Android, which are empty shells there
    testOptions { unitTests.isReturnDefaultValues = true }
    buildFeatures { buildConfig = true }
}

dependencies {
    // Used by the generated bindings to call into Rust
    implementation("net.java.dev.jna:jna:5.17.0@aar")
    testImplementation("junit:junit:4.13.2")
}

// The app has to work on phones without Google Play services. This also catches them when
// another library brings them in.
configurations.configureEach {
    resolutionStrategy.eachDependency {
        val forbidden = listOf("com.google.android.gms", "com.google.firebase", "com.google.android.play")
        if (forbidden.any { requested.group.startsWith(it) }) {
            throw GradleException("${requested.group}:${requested.name} needs Google Play services")
        }
    }
}

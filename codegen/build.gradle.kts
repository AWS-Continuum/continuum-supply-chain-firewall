// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

// Generates the Decision API client with the public smithy-rs code generator.
// Run scripts/generate-decision-client.sh rather than this build directly.
buildscript {
    dependencies {
        constraints {
            // The Smithy Gradle plugin accepts any Smithy 1.x and would take
            // the newest release. Keep it on the version the generator uses.
            for (artifact in listOf("smithy-model", "smithy-build", "smithy-cli")) {
                add("classpath", "software.amazon.smithy:$artifact") {
                    version { strictly("1.73.0") }
                }
            }
        }
    }
}

plugins {
    java
    id("software.amazon.smithy.gradle.smithy-base") version "1.3.0"
}

repositories {
    mavenCentral()
}

dependencies {
    // The smithy-rs generator for AWS SDK style clients. The generated
    // Cargo.toml records the smithy-rs commit it was built from.
    smithyBuild("software.amazon.smithy.rust:codegen-aws-sdk:0.1.31")
    // The aws.api, aws.auth and aws.protocols traits the model uses.
    implementation("software.amazon.smithy:smithy-aws-traits:1.73.0")
    // The endpointRuleSet trait and the aws.partition and aws.parseArn
    // functions the public endpoint rule set uses.
    implementation("software.amazon.smithy:smithy-rules-engine:1.73.0")
    implementation("software.amazon.smithy:smithy-aws-endpoints:1.73.0")
}

smithy {
    // Leave the model files as they are.
    format.set(false)
}

sourceSets {
    main {
        smithy {
            srcDir("model")
        }
    }
}

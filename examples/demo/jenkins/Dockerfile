FROM jenkins/jenkins:2.580.3-lts-jdk21@sha256:161ec15b027ea80911256552191034bf2aaede1aa39dd06ca1fef60d9b585be5
RUN jenkins-plugin-cli --plugins configuration-as-code job-dsl workflow-aggregator cloudbees-folder matrix-auth

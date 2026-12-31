// Read two planar stereo signals, reference first, as 48 kHz float32.
#include "zimt/zimtohrli.h"

#include <array>
#include <cstdio>
#include <cstdlib>
#include <vector>

int main(int argc, char** argv) {
    if (argc != 2 || std::atoi(argv[1]) != 2) return 1;
    std::array<float, 8192> block;
    std::vector<float> pcm;
    while (auto n = std::fread(block.data(), sizeof(float), block.size(), stdin)) {
        pcm.insert(pcm.end(), block.begin(), block.begin() + n);
    }
    if (std::ferror(stdin) || pcm.empty() || pcm.size() % 4 != 0) return 1;
    const auto frames = pcm.size() / 4;
    zimtohrli::Zimtohrli model;
    auto analyze = [&](int plane) {
        return model.Analyze(zimtohrli::Span<const float>(pcm.data() + frames * plane, frames));
    };
    for (int channel = 0; channel < 2; ++channel) {
        auto reference = analyze(channel);
        auto test = analyze(channel + 2);
        std::printf("%.9g\n", model.Distance(reference, test));
    }
}
